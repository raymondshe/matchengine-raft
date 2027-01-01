//! PostgreSQL history projector for the perp ledger.

use std::fmt;
use std::time::Duration;

use matchengine_raft::order_book::OrderType;
use matchengine_raft::order_book::TimeInForce;
use matchengine_raft::order_book::VolumeUnit;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_postgres::Client;
use tokio_postgres::NoTls;
use tokio_postgres::Transaction;

use crate::client::ClientError;
use crate::client::PerpLedgerClient;
use crate::projection::ProjectedFill;
use crate::projection::ProjectedOrder;
use crate::projection::ProjectionDelta;
use crate::projection::ProjectionEntry;
use crate::projection::ProjectionFeedPage;
use crate::projection::ProjectionSnapshot;
use crate::projection::fixed_decimal;
use crate::projection::id_decimal;
use crate::projection::order_side_code;
use crate::types::BridgeTransfer;

/// Ordered SQL migrations embedded in the binary.
pub const MIGRATIONS: &[(&str, &str)] = &[(
    "perp_0001_history",
    include_str!("../migrations/perp_0001_history.sql"),
)];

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
}

impl Default for ProjectorConfig {
    fn default() -> Self {
        Self {
            stream: "perp-ledger".to_string(),
            batch_size: 512,
            poll_ms: 200,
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
            "INSERT INTO perp_projector_checkpoint (stream, projected_seq, updated_at)\n\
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
            "INSERT INTO perp_ledger_journal (stream, ledger_seq, entry_no, payload_hash)\n\
             VALUES ($1, $2, $3, $4)\n\
             ON CONFLICT (stream, ledger_seq, entry_no) DO NOTHING",
            &[&stream, &seq, &entry_no, &hash_slice],
        )
        .await?;
    if inserted == 0 {
        let existing = transaction
            .query_one(
                "SELECT payload_hash FROM perp_ledger_journal\n\
                 WHERE stream = $1 AND ledger_seq = $2 AND entry_no = $3",
                &[&stream, &seq, &entry_no],
            )
            .await?;
        let existing: Vec<u8> = existing.get(0);
        if existing.as_slice() != hash_slice {
            return Err(ProjectorError::Protocol(format!(
                "perp ledger journal payload hash mismatch at {stream} seq {} entry {}",
                entry.seq, entry.entry_no
            )));
        }
    }
    transaction
        .execute(
            "INSERT INTO perp_ledger_entries\n\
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
    apply_delta(transaction, stream, seq, &entry.delta).await
}

async fn replace_stream(
    transaction: &Transaction<'_>,
    stream: &str,
    snapshot: &ProjectionSnapshot,
) -> Result<(), ProjectorError> {
    let seq = seq_i64(snapshot.seq)?;
    let delta = snapshot.clone().into_replace_delta();
    apply_delta(transaction, stream, seq, &delta).await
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

async fn apply_delta(
    transaction: &Transaction<'_>,
    stream: &str,
    seq: i64,
    delta: &ProjectionDelta,
) -> Result<(), ProjectorError> {
    for chunk in delta.orders.chunks(32) {
        futures::future::try_join_all(chunk.iter().map(|(order_id, projected)| {
            upsert_order(transaction, stream, seq, *order_id, projected)
        }))
        .await?;
    }
    for chunk in delta.fills.chunks(32) {
        futures::future::try_join_all(
            chunk
                .iter()
                .map(|fill| upsert_fill(transaction, stream, seq, fill)),
        )
        .await?;
    }
    for chunk in delta.transfers.chunks(32) {
        futures::future::try_join_all(
            chunk
                .iter()
                .map(|(_, transfer)| upsert_transfer(transaction, stream, seq, transfer)),
        )
        .await?;
    }
    Ok(())
}

async fn upsert_order(
    transaction: &Transaction<'_>,
    stream: &str,
    seq: i64,
    order_id: u128,
    projected: &ProjectedOrder,
) -> Result<(), ProjectorError> {
    let order_id = id_decimal(order_id);
    let intent = &projected.intent;
    let user = intent.user.to_string();
    let target = projected.target.to_string();
    let instrument = intent.instrument.to_string();
    let client_key = id_decimal(intent.client_key);
    let side = order_side_code(intent.side);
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
    let leverage = i32::try_from(intent.leverage).map_err(|_| {
        ProjectorError::Protocol(format!("leverage {} exceeds integer", intent.leverage))
    })?;
    let created_seq = seq_i64(intent.created_seq)?;
    let updated_seq = seq_i64(intent.updated_seq)?;
    transaction
        .execute(
            "INSERT INTO perp_order_history\n\
             (stream, order_id, user_id, target_id, instrument_id, client_key, side,\n\
              price, volume, filled_volume, state, cancel_pending, pending_amend,\n\
              engine_id, engine_sequence, client_order_id, engine_timestamp, order_kind,\n\
              post_only, time_in_force, stop_price, display_volume, volume_unit,\n\
              requested_volume, leverage, reduce_only, created_seq, updated_seq, last_seq)\n\
             VALUES ($1, CAST($2::text AS numeric(39, 0)), CAST($3::text AS numeric(39, 0)),\n\
                     CAST($4::text AS numeric(39, 0)), CAST($5::text AS numeric(39, 0)),\n\
                     CAST($6::text AS numeric(39, 0)), $7,\n\
                     CAST($8::text AS numeric(39, 18)), CAST($9::text AS numeric(39, 18)),\n\
                     CAST($10::text AS numeric(39, 18)), $11, $12, $13,\n\
                     CAST($14::text AS numeric(39, 0)), CAST($15::text AS numeric(39, 0)),\n\
                     $16, $17, $18, $19, $20,\n\
                     CAST($21::text AS numeric(39, 18)), CAST($22::text AS numeric(39, 18)),\n\
                     $23, CAST($24::text AS numeric(39, 18)), $25, $26, $27, $28, $29)\n\
             ON CONFLICT (stream, order_id) DO UPDATE\n\
             SET user_id = EXCLUDED.user_id, target_id = EXCLUDED.target_id,\n\
                 instrument_id = EXCLUDED.instrument_id, client_key = EXCLUDED.client_key,\n\
                 side = EXCLUDED.side, price = EXCLUDED.price, volume = EXCLUDED.volume,\n\
                 filled_volume = EXCLUDED.filled_volume, state = EXCLUDED.state,\n\
                 cancel_pending = EXCLUDED.cancel_pending,\n\
                 pending_amend = EXCLUDED.pending_amend, engine_id = EXCLUDED.engine_id,\n\
                 engine_sequence = EXCLUDED.engine_sequence,\n\
                 client_order_id = EXCLUDED.client_order_id,\n\
                 engine_timestamp = EXCLUDED.engine_timestamp,\n\
                 order_kind = EXCLUDED.order_kind, post_only = EXCLUDED.post_only,\n\
                 time_in_force = EXCLUDED.time_in_force, stop_price = EXCLUDED.stop_price,\n\
                 display_volume = EXCLUDED.display_volume, volume_unit = EXCLUDED.volume_unit,\n\
                 requested_volume = EXCLUDED.requested_volume, leverage = EXCLUDED.leverage,\n\
                 reduce_only = EXCLUDED.reduce_only, created_seq = EXCLUDED.created_seq,\n\
                 updated_seq = EXCLUDED.updated_seq, last_seq = EXCLUDED.last_seq",
            &[
                &stream,
                &order_id,
                &user,
                &target,
                &instrument,
                &client_key,
                &side,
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
                &leverage,
                &intent.reduce_only,
                &created_seq,
                &updated_seq,
                &seq,
            ],
        )
        .await?;
    Ok(())
}

async fn upsert_fill(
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
    let user = fill.user.to_string();
    let instrument = fill.instrument.to_string();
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
            "INSERT INTO perp_fills\n\
             (stream, target_id, engine_id, log_index, ordinal, order_id, order_sequence,\n\
              user_id, instrument_id, client_order_id, side, is_maker, price, volume,\n\
              notional, fee, fee_asset, realized_pnl, time_ms, trade_id, last_seq)\n\
             VALUES ($1, CAST($2::text AS numeric(39, 0)), CAST($3::text AS numeric(39, 0)),\n\
                     CAST($4::text AS numeric(39, 0)), $5, CAST($6::text AS numeric(39, 0)),\n\
                     CAST($7::text AS numeric(39, 0)), CAST($8::text AS numeric(39, 0)),\n\
                     CAST($9::text AS numeric(39, 0)), $10, $11, $12,\n\
                     CAST($13::text AS numeric(39, 18)), CAST($14::text AS numeric(39, 18)),\n\
                     CAST($15::text AS numeric(39, 18)), CAST($16::text AS numeric(39, 18)),\n\
                     $17, CAST($18::text AS numeric(39, 18)), $19,\n\
                     CAST($20::text AS numeric(39, 0)), $21)\n\
             ON CONFLICT (stream, target_id, engine_id, log_index, ordinal, order_id)\n\
             DO UPDATE SET order_sequence = EXCLUDED.order_sequence,\n\
                           instrument_id = EXCLUDED.instrument_id,\n\
                           client_order_id = EXCLUDED.client_order_id,\n\
                           is_maker = EXCLUDED.is_maker, fee = EXCLUDED.fee,\n\
                           fee_asset = EXCLUDED.fee_asset, realized_pnl = EXCLUDED.realized_pnl,\n\
                           time_ms = EXCLUDED.time_ms, trade_id = EXCLUDED.trade_id,\n\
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
                &instrument,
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

async fn upsert_transfer(
    transaction: &Transaction<'_>,
    stream: &str,
    seq: i64,
    transfer: &BridgeTransfer,
) -> Result<(), ProjectorError> {
    let transfer_id = id_decimal(transfer.transfer_id);
    let user = transfer.user.to_string();
    let asset = i64::from(transfer.asset);
    let amount = fixed_decimal(transfer.amount);
    let direction = transfer.direction.as_str();
    let state = transfer.state.as_str();
    let reason = transfer.reason.as_str();
    let created_ms = i64::try_from(transfer.created_ms).map_err(|_| {
        ProjectorError::Protocol(format!(
            "transfer created_ms {} exceeds bigint",
            transfer.created_ms
        ))
    })?;
    let updated_ms = i64::try_from(transfer.updated_ms).map_err(|_| {
        ProjectorError::Protocol(format!(
            "transfer updated_ms {} exceeds bigint",
            transfer.updated_ms
        ))
    })?;
    let updated_seq = seq_i64(transfer.updated_seq)?;
    transaction
        .execute(
            "INSERT INTO perp_transfers\n\
             (stream, transfer_id, user_id, asset_id, amount, direction, state, reason,\n\
              created_ms, updated_ms, updated_seq, last_seq)\n\
             VALUES ($1, CAST($2::text AS numeric(39, 0)), CAST($3::text AS numeric(39, 0)),\n\
                     $4, CAST($5::text AS numeric(39, 18)), $6, $7, $8, $9, $10, $11, $12)\n\
             ON CONFLICT (stream, transfer_id) DO UPDATE\n\
             SET user_id = EXCLUDED.user_id, asset_id = EXCLUDED.asset_id,\n\
                 amount = EXCLUDED.amount, direction = EXCLUDED.direction,\n\
                 state = EXCLUDED.state, reason = EXCLUDED.reason,\n\
                 created_ms = EXCLUDED.created_ms, updated_ms = EXCLUDED.updated_ms,\n\
                 updated_seq = EXCLUDED.updated_seq, last_seq = EXCLUDED.last_seq",
            &[
                &stream,
                &transfer_id,
                &user,
                &asset,
                &amount,
                &direction,
                &state,
                &reason,
                &created_ms,
                &updated_ms,
                &updated_seq,
                &seq,
            ],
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

pub async fn run(
    ledger: PerpLedgerClient,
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
                        tracing::warn!(%error, "perp projection migration failed; retrying");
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
        let page = match ledger.projection_feed(current_checkpoint, batch_size).await {
            Ok(page) => page,
            Err(error) => {
                tracing::warn!(%error, "perp projection feed failed; retrying");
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
                            "perp projection snapshot replaced"
                        );
                    } else {
                        tracing::debug!(
                            stream = %config.stream,
                            checkpoint = progress.checkpoint,
                            entries = progress.applied_entries,
                            "perp projection batch applied"
                        );
                    }
                }
                if !changed || !progress.did_work() {
                    wait_or_shutdown(&mut shutdown, poll).await;
                }
            }
            Err(error) => {
                tracing::warn!(%error, "perp projection batch failed; retrying from checkpoint");
                client = None;
                wait_or_shutdown(&mut shutdown, poll).await;
            }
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
        assert_eq!(MIGRATIONS.len(), 1);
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
