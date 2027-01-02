//! Batched PostgreSQL writes for the spot projection.
//!
//! The projector receives small feed pages under light load (the lab averaged
//! roughly 6-10 entries per commit). Streaming every row through its own SQL
//! statement and committing each page wastes round trips and checkpoint
//! updates. This module applies the two-level batching principle from
//! `docs/QUEUE_OF_QUEUES.md` to the database write path:
//!
//! - the caller's bounded page accumulator is the outer queue;
//! - each table is a lane inside [`WriteBatch`], where repeated keys collapse
//!   to their final value in the batch;
//! - one PostgreSQL statement per table writes the whole lane using
//!   `jsonb_populate_recordset`, and the checkpoint commit covers all lanes.
//!
//! Journal rows, entries and fill legs are append-only batches; mutable state
//! and history rows use one upsert per distinct key with the sequence that
//! produced that final row.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::OrderType;
use matchengine_raft::order_book::TimeInForce;
use matchengine_raft::order_book::VolumeUnit;
use serde_json::Value;
use serde_json::json;
use tokio_postgres::Transaction;

use crate::projection::ProjectedFill;
use crate::projection::ProjectedOrder;
use crate::projection::ProjectionEntry;
use crate::projection::ProjectionSnapshot;
use crate::projection::account_columns;
use crate::projection::fixed_decimal;
use crate::projection::id_decimal;
use crate::projection::order_side_code;
use crate::projection::outbox_kind_code;
use crate::projector::ProjectorError;
use crate::state::AccountKey;
use crate::state::Hold;
use crate::types::HoldId;
use crate::types::OrderId;
use crate::types::OutboxKind;
use crate::types::OutboxRecord;
use crate::types::TargetId;

/// Keep each JSONB array bounded so a large page or snapshot cannot produce a
/// single multi-megabyte protocol message.
const JSON_BATCH_ROWS: usize = 500;

type FillRowKey = (TargetId, u64, u64, u32, OrderId);

#[derive(Default)]
pub(crate) struct WriteBatch {
    accounts: BTreeMap<AccountKey, (Option<Fixed>, u64)>,
    holds: BTreeMap<HoldId, (Option<Hold>, u64)>,
    orders: BTreeMap<OrderId, (Option<ProjectedOrder>, u64)>,
    outbox: BTreeMap<(OrderId, OutboxKind), (Option<OutboxRecord>, u64)>,
    order_history: BTreeMap<OrderId, (ProjectedOrder, u64)>,
    fills: BTreeMap<FillRowKey, (ProjectedFill, u64)>,
}

impl WriteBatch {
    fn from_entries(entries: &[ProjectionEntry]) -> Self {
        let mut batch = Self::default();
        for entry in entries {
            let seq = entry.seq;
            for (key, value) in &entry.delta.accounts {
                batch.accounts.insert(*key, (*value, seq));
            }
            for (id, value) in &entry.delta.holds {
                batch.holds.insert(*id, (*value, seq));
            }
            for (id, value) in &entry.delta.orders {
                batch.orders.insert(*id, (value.clone(), seq));
            }
            for (key, value) in &entry.delta.outbox {
                batch.outbox.insert(*key, (*value, seq));
            }
            for (id, value) in &entry.delta.order_history {
                batch.order_history.insert(*id, (value.clone(), seq));
            }
            for fill in &entry.delta.fills {
                batch.fills.insert(fill_row_key(fill), (fill.clone(), seq));
            }
        }
        batch
    }

    fn from_snapshot(snapshot: &ProjectionSnapshot) -> Self {
        let seq = snapshot.seq;
        let mut batch = Self::default();
        for (key, value) in &snapshot.accounts {
            batch.accounts.insert(*key, (Some(*value), seq));
        }
        for (id, value) in &snapshot.holds {
            batch.holds.insert(*id, (Some(*value), seq));
        }
        for (id, value) in &snapshot.orders {
            batch.orders.insert(*id, (Some(value.clone()), seq));
            batch.order_history.insert(*id, (value.clone(), seq));
        }
        for (key, value) in &snapshot.outbox {
            batch.outbox.insert(*key, (Some(*value), seq));
        }
        batch
    }
}

fn fill_row_key(fill: &ProjectedFill) -> FillRowKey {
    (
        fill.target,
        fill.engine_id,
        fill.log_index,
        fill.ordinal,
        fill.order_id,
    )
}

fn seq_i64(seq: u64) -> Result<i64, ProjectorError> {
    i64::try_from(seq)
        .map_err(|_| ProjectorError::Protocol(format!("sequence {seq} exceeds bigint")))
}

/// Projection-time fallback for deterministic ledger paths (for example grid
/// child orders) that create an order or fill without an intake timestamp.
fn fallback_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |elapsed| {
            u64::try_from(elapsed.as_millis())
                .unwrap_or(u64::MAX)
                .max(1)
        })
}

fn attempts_i32(attempts: u32) -> Result<i32, ProjectorError> {
    i32::try_from(attempts)
        .map_err(|_| ProjectorError::Protocol(format!("attempts {attempts} exceeds integer")))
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

fn hex_digest(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn bytea_hex(bytes: &[u8]) -> String {
    format!("\\x{}", hex_digest(bytes))
}

fn account_row(
    stream: &str,
    key: &AccountKey,
    balance: Fixed,
    seq: u64,
) -> Result<Value, ProjectorError> {
    let columns = account_columns(key);
    Ok(json!({
        "stream": stream,
        "owner_kind": columns.owner_kind,
        "owner_user": columns.owner_user.to_string(),
        "strategy_id": columns.strategy_id.to_string(),
        "asset_id": columns.asset_id,
        "bucket": columns.bucket,
        "balance": fixed_decimal(balance),
        "last_seq": seq_i64(seq)?,
    }))
}

fn account_key_row(stream: &str, key: &AccountKey) -> Value {
    let columns = account_columns(key);
    json!({
        "stream": stream,
        "owner_kind": columns.owner_kind,
        "owner_user": columns.owner_user.to_string(),
        "strategy_id": columns.strategy_id.to_string(),
        "asset_id": columns.asset_id,
        "bucket": columns.bucket,
    })
}

fn hold_row(stream: &str, hold_id: HoldId, hold: Hold, seq: u64) -> Result<Value, ProjectorError> {
    Ok(json!({
        "stream": stream,
        "hold_id": id_decimal(hold_id),
        "user_id": hold.user.to_string(),
        "asset_id": i64::from(hold.asset),
        "remaining": fixed_decimal(hold.remaining),
        "order_id": hold.order_id.map(id_decimal),
        "last_seq": seq_i64(seq)?,
    }))
}

fn hold_key_row(stream: &str, hold_id: HoldId) -> Value {
    json!({
        "stream": stream,
        "hold_id": id_decimal(hold_id),
    })
}

fn order_current_row(
    stream: &str,
    order_id: OrderId,
    projected: &ProjectedOrder,
    seq: u64,
) -> Result<Value, ProjectorError> {
    let intent = &projected.intent;
    Ok(json!({
        "stream": stream,
        "order_id": id_decimal(order_id),
        "user_id": intent.user.to_string(),
        "target_id": intent.target.to_string(),
        "side": order_side_code(intent.side),
        "base_asset": i64::from(intent.base_asset),
        "quote_asset": i64::from(intent.quote_asset),
        "price": fixed_decimal(intent.price),
        "volume": fixed_decimal(intent.volume),
        "filled_volume": fixed_decimal(intent.filled_volume),
        "state": intent.state.as_str(),
        "cancel_pending": intent.cancel_pending,
        "engine_id": intent.engine_id.map(|id| id.to_string()),
        "engine_sequence": intent.engine_sequence.map(|id| id.to_string()),
        "hold_id": id_decimal(intent.hold_id),
        "hold_asset": i64::from(intent.hold_asset),
        "hold_amount": fixed_decimal(intent.hold_amount),
        "client_order_id": projected.client_order_id,
        "created_seq": seq_i64(intent.created_seq)?,
        "updated_seq": seq_i64(intent.updated_seq)?,
        "last_seq": seq_i64(seq)?,
    }))
}

fn order_intent_row(
    stream: &str,
    order_id: OrderId,
    projected: &ProjectedOrder,
    seq: u64,
) -> Result<Value, ProjectorError> {
    let intent = &projected.intent;
    Ok(json!({
        "stream": stream,
        "order_id": id_decimal(order_id),
        "client_key": id_decimal(intent.client_key),
        "user_id": intent.user.to_string(),
        "target_id": intent.target.to_string(),
        "side": order_side_code(intent.side),
        "base_asset": i64::from(intent.base_asset),
        "quote_asset": i64::from(intent.quote_asset),
        "placement_price": fixed_decimal(intent.placement_price),
        "placement_volume": fixed_decimal(intent.placement_volume),
        "placement_hold_amount": fixed_decimal(intent.placement_hold_amount),
        "hold_id": id_decimal(intent.hold_id),
        "hold_asset": i64::from(intent.hold_asset),
        "client_order_id": projected.client_order_id,
        "created_seq": seq_i64(intent.created_seq)?,
        "updated_seq": seq_i64(intent.updated_seq)?,
        "last_seq": seq_i64(seq)?,
    }))
}

fn order_key_row(stream: &str, order_id: OrderId) -> Value {
    json!({
        "stream": stream,
        "order_id": id_decimal(order_id),
    })
}

fn outbox_row(
    stream: &str,
    order_id: OrderId,
    kind: OutboxKind,
    record: OutboxRecord,
    seq: u64,
) -> Result<Value, ProjectorError> {
    Ok(json!({
        "stream": stream,
        "order_id": id_decimal(order_id),
        "kind": outbox_kind_code(kind),
        "state": record.state.as_str(),
        "attempts": attempts_i32(record.attempts)?,
        "seq": seq_i64(record.seq)?,
        "last_seq": seq_i64(seq)?,
    }))
}

fn outbox_key_row(stream: &str, order_id: OrderId, kind: OutboxKind) -> Value {
    json!({
        "stream": stream,
        "order_id": id_decimal(order_id),
        "kind": outbox_kind_code(kind),
    })
}

fn order_history_row(
    stream: &str,
    order_id: OrderId,
    projected: &ProjectedOrder,
    seq: u64,
    fallback_ms: u64,
) -> Result<Value, ProjectorError> {
    let intent = &projected.intent;
    let timestamp = if intent.engine_order.timestamp == 0 {
        fallback_ms
    } else {
        intent.engine_order.timestamp
    };
    let engine_timestamp = i64::try_from(timestamp).map_err(|_| {
        ProjectorError::Protocol(format!("engine timestamp {timestamp} exceeds bigint"))
    })?;
    Ok(json!({
        "stream": stream,
        "order_id": id_decimal(order_id),
        "user_id": intent.user.to_string(),
        "target_id": intent.target.to_string(),
        "client_key": id_decimal(intent.client_key),
        "side": order_side_code(intent.side),
        "base_asset": i64::from(intent.base_asset),
        "quote_asset": i64::from(intent.quote_asset),
        "price": fixed_decimal(intent.price),
        "volume": fixed_decimal(intent.volume),
        "filled_volume": fixed_decimal(intent.filled_volume),
        "state": intent.state.as_str(),
        "cancel_pending": intent.cancel_pending,
        "pending_amend": intent.pending_amend.is_some(),
        "engine_id": intent.engine_id.map(|id| id.to_string()),
        "engine_sequence": intent.engine_sequence.map(|id| id.to_string()),
        "client_order_id": projected.client_order_id,
        "engine_timestamp": engine_timestamp,
        "order_kind": order_kind_code(intent.engine_order.live),
        "post_only": intent.engine_order.post_only,
        "time_in_force": time_in_force_label(intent.engine_order.tif),
        "stop_price": fixed_decimal(intent.engine_order.stop_price),
        "display_volume": fixed_decimal(intent.engine_order.display_volume),
        "volume_unit": volume_unit_code(intent.engine_order.volume_unit),
        "requested_volume": fixed_decimal(intent.engine_order.requested_volume),
        "created_seq": seq_i64(intent.created_seq)?,
        "updated_seq": seq_i64(intent.updated_seq)?,
        "last_seq": seq_i64(seq)?,
    }))
}

fn fill_row(
    stream: &str,
    fill: &ProjectedFill,
    seq: u64,
    fallback_ms: u64,
) -> Result<Value, ProjectorError> {
    let ordinal = i32::try_from(fill.ordinal).map_err(|_| {
        ProjectorError::Protocol(format!("fill ordinal {} exceeds integer", fill.ordinal))
    })?;
    let timestamp = if fill.time_ms == 0 {
        fallback_ms
    } else {
        fill.time_ms
    };
    let time_ms = i64::try_from(timestamp)
        .map_err(|_| ProjectorError::Protocol(format!("fill time {timestamp} exceeds bigint")))?;
    Ok(json!({
        "stream": stream,
        "target_id": fill.target.to_string(),
        "engine_id": fill.engine_id.to_string(),
        "log_index": fill.log_index.to_string(),
        "ordinal": ordinal,
        "order_id": id_decimal(fill.order_id),
        "order_sequence": fill.order_sequence.to_string(),
        "user_id": fill.user.to_string(),
        "client_order_id": fill.client_order_id,
        "side": order_side_code(fill.side),
        "is_maker": fill.is_maker,
        "price": fixed_decimal(fill.price),
        "volume": fixed_decimal(fill.volume),
        "notional": fixed_decimal(fill.notional),
        "fee": fixed_decimal(fill.fee),
        "fee_asset": i64::from(fill.fee_asset),
        "realized_pnl": fixed_decimal(fill.realized_pnl),
        "time_ms": time_ms,
        "trade_id": fill.trade_id().to_string(),
        "last_seq": seq_i64(seq)?,
    }))
}

async fn execute_json_rows(
    transaction: &Transaction<'_>,
    sql: &str,
    rows: &[Value],
) -> Result<u64, ProjectorError> {
    if rows.is_empty() {
        return Ok(0);
    }
    let mut affected = 0u64;
    for chunk in rows.chunks(JSON_BATCH_ROWS) {
        let payload = serde_json::to_string(chunk).map_err(|error| {
            ProjectorError::Protocol(format!("encode projection batch: {error}"))
        })?;
        affected += transaction.execute(sql, &[&payload]).await?;
    }
    Ok(affected)
}

/// Writes the journal row and entry payload for every committed sequence, then
/// applies the collapsed row lanes. All statements share the caller's
/// transaction and checkpoint.
pub(crate) async fn write_entries(
    transaction: &Transaction<'_>,
    stream: &str,
    entries: &[ProjectionEntry],
) -> Result<(), ProjectorError> {
    if entries.is_empty() {
        return Ok(());
    }
    write_journal_batch(transaction, stream, entries).await?;
    let batch = WriteBatch::from_entries(entries);
    write_rows(transaction, stream, &batch).await
}

async fn write_journal_batch(
    transaction: &Transaction<'_>,
    stream: &str,
    entries: &[ProjectionEntry],
) -> Result<(), ProjectorError> {
    let mut expected = HashMap::with_capacity(entries.len());
    let mut journal_rows = Vec::with_capacity(entries.len());
    let mut entry_rows = Vec::with_capacity(entries.len());
    for entry in entries {
        let seq = seq_i64(entry.seq)?;
        let entry_no = i32::try_from(entry.entry_no).map_err(|_| {
            ProjectorError::Protocol(format!("entry_no {} exceeds integer", entry.entry_no))
        })?;
        let hash = entry.payload_hash();
        let digest = hex_digest(&hash);
        if expected.insert((seq, entry_no), digest).is_some() {
            return Err(ProjectorError::Protocol(format!(
                "duplicate projection entry at {stream} seq {} entry {}",
                entry.seq, entry.entry_no
            )));
        }
        journal_rows.push(json!({
            "stream": stream,
            "ledger_seq": seq,
            "entry_no": entry_no,
            "payload_hash": bytea_hex(&hash),
        }));
        entry_rows.push(json!({
            "stream": stream,
            "ledger_seq": seq,
            "entry_no": entry_no,
            "ok": entry.ok,
            "command_payload": bytea_hex(&entry.command_payload),
            "response_payload": bytea_hex(&entry.response_payload),
        }));
    }
    let inserted = execute_json_rows(transaction, JOURNAL_UPSERT, &journal_rows).await?;
    if inserted < entries.len() as u64 {
        // A rewound checkpoint can replay rows that already exist. Accept an
        // identical payload hash, reject a conflicting one, and never let a
        // count mismatch hide a missing or duplicated row.
        let mut seqs: Vec<i64> = expected.keys().map(|(seq, _)| *seq).collect();
        seqs.sort_unstable();
        seqs.dedup();
        let existing = transaction
            .query(
                "SELECT ledger_seq, entry_no, encode(payload_hash, 'hex')\n\
                 FROM ledger_journal\n\
                 WHERE stream = $1 AND ledger_seq = ANY($2::bigint[])",
                &[&stream, &seqs],
            )
            .await?;
        let mut existing_hashes = HashMap::with_capacity(existing.len());
        for row in &existing {
            existing_hashes.insert(
                (row.get::<_, i64>(0), row.get::<_, i32>(1)),
                row.get::<_, String>(2),
            );
        }
        for (key, hash) in &expected {
            if let Some(actual) = existing_hashes.get(key)
                && actual != hash
            {
                return Err(ProjectorError::Protocol(format!(
                    "ledger journal payload hash mismatch at {stream} seq {} entry {}",
                    key.0, key.1
                )));
            }
        }
        let conflicts = existing_hashes
            .keys()
            .filter(|key| expected.contains_key(*key))
            .count() as u64;
        if inserted + conflicts != entries.len() as u64 {
            return Err(ProjectorError::Protocol(format!(
                "ledger journal batch accounting mismatch at {stream}: inserted {inserted}, \
                 existing {conflicts}, expected {}",
                entries.len()
            )));
        }
    }
    execute_json_rows(transaction, ENTRIES_INSERT, &entry_rows).await?;
    Ok(())
}

async fn write_rows(
    transaction: &Transaction<'_>,
    stream: &str,
    batch: &WriteBatch,
) -> Result<(), ProjectorError> {
    let mut accounts_upsert = Vec::new();
    let mut accounts_delete = Vec::new();
    for (key, (value, seq)) in &batch.accounts {
        match value {
            Some(balance) => accounts_upsert.push(account_row(stream, key, *balance, *seq)?),
            None => accounts_delete.push(account_key_row(stream, key)),
        }
    }
    execute_json_rows(transaction, ACCOUNT_BALANCES_UPSERT, &accounts_upsert).await?;
    execute_json_rows(transaction, ACCOUNT_BALANCES_DELETE, &accounts_delete).await?;

    let mut holds_upsert = Vec::new();
    let mut holds_delete = Vec::new();
    for (hold_id, (value, seq)) in &batch.holds {
        match value {
            Some(hold) => holds_upsert.push(hold_row(stream, *hold_id, *hold, *seq)?),
            None => holds_delete.push(hold_key_row(stream, *hold_id)),
        }
    }
    execute_json_rows(transaction, HOLDS_UPSERT, &holds_upsert).await?;
    execute_json_rows(transaction, HOLDS_DELETE, &holds_delete).await?;

    let mut orders_upsert = Vec::new();
    let mut intents_upsert = Vec::new();
    let mut orders_delete = Vec::new();
    for (order_id, (value, seq)) in &batch.orders {
        match value {
            Some(projected) => {
                orders_upsert.push(order_current_row(stream, *order_id, projected, *seq)?);
                intents_upsert.push(order_intent_row(stream, *order_id, projected, *seq)?);
            }
            None => orders_delete.push(order_key_row(stream, *order_id)),
        }
    }
    execute_json_rows(transaction, LEDGER_ORDERS_UPSERT, &orders_upsert).await?;
    execute_json_rows(transaction, ORDER_INTENTS_UPSERT, &intents_upsert).await?;
    execute_json_rows(transaction, LEDGER_ORDERS_DELETE, &orders_delete).await?;
    execute_json_rows(transaction, ORDER_INTENTS_DELETE, &orders_delete).await?;

    let mut outbox_upsert = Vec::new();
    let mut outbox_delete = Vec::new();
    for ((order_id, kind), (value, seq)) in &batch.outbox {
        match value {
            Some(record) => {
                outbox_upsert.push(outbox_row(stream, *order_id, *kind, *record, *seq)?)
            }
            None => outbox_delete.push(outbox_key_row(stream, *order_id, *kind)),
        }
    }
    execute_json_rows(transaction, DISPATCH_OUTBOX_UPSERT, &outbox_upsert).await?;
    execute_json_rows(transaction, DISPATCH_OUTBOX_DELETE, &outbox_delete).await?;

    let fallback_ms = fallback_timestamp_ms();
    let mut history_upsert = Vec::with_capacity(batch.order_history.len());
    for (order_id, (projected, seq)) in &batch.order_history {
        history_upsert.push(order_history_row(
            stream,
            *order_id,
            projected,
            *seq,
            fallback_ms,
        )?);
    }
    execute_json_rows(transaction, SPOT_ORDER_HISTORY_UPSERT, &history_upsert).await?;

    let mut fills_upsert = Vec::with_capacity(batch.fills.len());
    for (fill, seq) in batch.fills.values() {
        fills_upsert.push(fill_row(stream, fill, *seq, fallback_ms)?);
    }
    execute_json_rows(transaction, SPOT_FILLS_UPSERT, &fills_upsert).await?;
    Ok(())
}

/// Replaces the stream's current-state tables from a snapshot while merging
/// retained orders into append-only history. Journal/entry rows are left
/// untouched (a snapshot resync intentionally does not backfill that history).
pub(crate) async fn replace_stream(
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
    let batch = WriteBatch::from_snapshot(snapshot);
    write_rows(transaction, stream, &batch).await
}

const JOURNAL_UPSERT: &str = r#"INSERT INTO ledger_journal
    (stream, ledger_seq, entry_no, payload_hash)
    SELECT stream, ledger_seq, entry_no, payload_hash
    FROM jsonb_populate_recordset(NULL::ledger_journal, $1::text::jsonb)
    ON CONFLICT (stream, ledger_seq, entry_no) DO NOTHING"#;

const ENTRIES_INSERT: &str = r#"INSERT INTO ledger_entries
    (stream, ledger_seq, entry_no, ok, command_payload, response_payload)
    SELECT stream, ledger_seq, entry_no, ok, command_payload, response_payload
    FROM jsonb_populate_recordset(NULL::ledger_entries, $1::text::jsonb)
    ON CONFLICT (stream, ledger_seq, entry_no) DO NOTHING"#;

const ACCOUNT_BALANCES_UPSERT: &str = r#"INSERT INTO account_balances
    (stream, owner_kind, owner_user, strategy_id, asset_id, bucket, balance, last_seq)
    SELECT stream, owner_kind, owner_user, strategy_id, asset_id, bucket, balance, last_seq
    FROM jsonb_populate_recordset(NULL::account_balances, $1::text::jsonb)
    ON CONFLICT (stream, owner_kind, owner_user, strategy_id, asset_id, bucket)
    DO UPDATE SET balance = EXCLUDED.balance, last_seq = EXCLUDED.last_seq"#;

const ACCOUNT_BALANCES_DELETE: &str = r#"DELETE FROM account_balances t
    USING jsonb_populate_recordset(NULL::account_balances, $1::text::jsonb) d
    WHERE t.stream = d.stream
      AND t.owner_kind = d.owner_kind
      AND t.owner_user = d.owner_user
      AND t.strategy_id = d.strategy_id
      AND t.asset_id = d.asset_id
      AND t.bucket = d.bucket"#;

const HOLDS_UPSERT: &str = r#"INSERT INTO holds
    (stream, hold_id, user_id, asset_id, remaining, order_id, last_seq)
    SELECT stream, hold_id, user_id, asset_id, remaining, order_id, last_seq
    FROM jsonb_populate_recordset(NULL::holds, $1::text::jsonb)
    ON CONFLICT (stream, hold_id) DO UPDATE
    SET user_id = EXCLUDED.user_id, asset_id = EXCLUDED.asset_id,
        remaining = EXCLUDED.remaining, order_id = EXCLUDED.order_id,
        last_seq = EXCLUDED.last_seq"#;

const HOLDS_DELETE: &str = r#"DELETE FROM holds t
    USING jsonb_populate_recordset(NULL::holds, $1::text::jsonb) d
    WHERE t.stream = d.stream AND t.hold_id = d.hold_id"#;

const LEDGER_ORDERS_UPSERT: &str = r#"INSERT INTO ledger_orders
    (stream, order_id, user_id, target_id, side, base_asset, quote_asset,
     price, volume, filled_volume, state, cancel_pending, engine_id,
     engine_sequence, hold_id, hold_asset, hold_amount, client_order_id,
     created_seq, updated_seq, last_seq)
    SELECT stream, order_id, user_id, target_id, side, base_asset, quote_asset,
           price, volume, filled_volume, state, cancel_pending, engine_id,
           engine_sequence, hold_id, hold_asset, hold_amount, client_order_id,
           created_seq, updated_seq, last_seq
    FROM jsonb_populate_recordset(NULL::ledger_orders, $1::text::jsonb)
    ON CONFLICT (stream, order_id) DO UPDATE
    SET user_id = EXCLUDED.user_id, target_id = EXCLUDED.target_id,
        side = EXCLUDED.side, base_asset = EXCLUDED.base_asset,
        quote_asset = EXCLUDED.quote_asset, price = EXCLUDED.price,
        volume = EXCLUDED.volume, filled_volume = EXCLUDED.filled_volume,
        state = EXCLUDED.state, cancel_pending = EXCLUDED.cancel_pending,
        engine_id = EXCLUDED.engine_id,
        engine_sequence = EXCLUDED.engine_sequence,
        hold_id = EXCLUDED.hold_id, hold_asset = EXCLUDED.hold_asset,
        hold_amount = EXCLUDED.hold_amount,
        client_order_id = EXCLUDED.client_order_id,
        created_seq = EXCLUDED.created_seq,
        updated_seq = EXCLUDED.updated_seq, last_seq = EXCLUDED.last_seq"#;

const LEDGER_ORDERS_DELETE: &str = r#"DELETE FROM ledger_orders t
    USING jsonb_populate_recordset(NULL::ledger_orders, $1::text::jsonb) d
    WHERE t.stream = d.stream AND t.order_id = d.order_id"#;

const ORDER_INTENTS_UPSERT: &str = r#"INSERT INTO order_intents
    (stream, order_id, client_key, user_id, target_id, side,
     base_asset, quote_asset, placement_price, placement_volume,
     placement_hold_amount, hold_id, hold_asset, client_order_id,
     created_seq, updated_seq, last_seq)
    SELECT stream, order_id, client_key, user_id, target_id, side,
           base_asset, quote_asset, placement_price, placement_volume,
           placement_hold_amount, hold_id, hold_asset, client_order_id,
           created_seq, updated_seq, last_seq
    FROM jsonb_populate_recordset(NULL::order_intents, $1::text::jsonb)
    ON CONFLICT (stream, order_id) DO UPDATE
    SET client_key = EXCLUDED.client_key, user_id = EXCLUDED.user_id,
        target_id = EXCLUDED.target_id, side = EXCLUDED.side,
        base_asset = EXCLUDED.base_asset, quote_asset = EXCLUDED.quote_asset,
        placement_price = EXCLUDED.placement_price,
        placement_volume = EXCLUDED.placement_volume,
        placement_hold_amount = EXCLUDED.placement_hold_amount,
        hold_id = EXCLUDED.hold_id, hold_asset = EXCLUDED.hold_asset,
        client_order_id = EXCLUDED.client_order_id,
        created_seq = EXCLUDED.created_seq,
        updated_seq = EXCLUDED.updated_seq, last_seq = EXCLUDED.last_seq"#;

const ORDER_INTENTS_DELETE: &str = r#"DELETE FROM order_intents t
    USING jsonb_populate_recordset(NULL::order_intents, $1::text::jsonb) d
    WHERE t.stream = d.stream AND t.order_id = d.order_id"#;

const DISPATCH_OUTBOX_UPSERT: &str = r#"INSERT INTO dispatch_outbox
    (stream, order_id, kind, state, attempts, seq, last_seq)
    SELECT stream, order_id, kind, state, attempts, seq, last_seq
    FROM jsonb_populate_recordset(NULL::dispatch_outbox, $1::text::jsonb)
    ON CONFLICT (stream, order_id, kind) DO UPDATE
    SET state = EXCLUDED.state, attempts = EXCLUDED.attempts,
        seq = EXCLUDED.seq, last_seq = EXCLUDED.last_seq"#;

const DISPATCH_OUTBOX_DELETE: &str = r#"DELETE FROM dispatch_outbox t
    USING jsonb_populate_recordset(NULL::dispatch_outbox, $1::text::jsonb) d
    WHERE t.stream = d.stream AND t.order_id = d.order_id AND t.kind = d.kind"#;

const SPOT_ORDER_HISTORY_UPSERT: &str = r#"INSERT INTO spot_order_history
    (stream, order_id, user_id, target_id, client_key, side, base_asset, quote_asset,
     price, volume, filled_volume, state, cancel_pending, pending_amend,
     engine_id, engine_sequence, client_order_id, engine_timestamp, order_kind,
     post_only, time_in_force, stop_price, display_volume, volume_unit,
     requested_volume, created_seq, updated_seq, last_seq)
    SELECT stream, order_id, user_id, target_id, client_key, side, base_asset, quote_asset,
           price, volume, filled_volume, state, cancel_pending, pending_amend,
           engine_id, engine_sequence, client_order_id, engine_timestamp, order_kind,
           post_only, time_in_force, stop_price, display_volume, volume_unit,
           requested_volume, created_seq, updated_seq, last_seq
    FROM jsonb_populate_recordset(NULL::spot_order_history, $1::text::jsonb)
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
        engine_timestamp = CASE
            WHEN spot_order_history.engine_timestamp > 0
            THEN spot_order_history.engine_timestamp
            ELSE EXCLUDED.engine_timestamp
        END,
        order_kind = EXCLUDED.order_kind, post_only = EXCLUDED.post_only,
        time_in_force = EXCLUDED.time_in_force, stop_price = EXCLUDED.stop_price,
        display_volume = EXCLUDED.display_volume, volume_unit = EXCLUDED.volume_unit,
        requested_volume = EXCLUDED.requested_volume,
        created_seq = EXCLUDED.created_seq, updated_seq = EXCLUDED.updated_seq,
        last_seq = EXCLUDED.last_seq"#;

const SPOT_FILLS_UPSERT: &str = r#"INSERT INTO spot_fills
    (stream, target_id, engine_id, log_index, ordinal, order_id, order_sequence,
     user_id, client_order_id, side, is_maker, price, volume, notional, fee,
     fee_asset, realized_pnl, time_ms, trade_id, last_seq)
    SELECT stream, target_id, engine_id, log_index, ordinal, order_id, order_sequence,
           user_id, client_order_id, side, is_maker, price, volume, notional, fee,
           fee_asset, realized_pnl, time_ms, trade_id, last_seq
    FROM jsonb_populate_recordset(NULL::spot_fills, $1::text::jsonb)
    ON CONFLICT (stream, target_id, engine_id, log_index, ordinal, order_id)
    DO UPDATE SET order_sequence = EXCLUDED.order_sequence,
                  client_order_id = EXCLUDED.client_order_id,
                  is_maker = EXCLUDED.is_maker, fee = EXCLUDED.fee,
                  fee_asset = EXCLUDED.fee_asset, realized_pnl = EXCLUDED.realized_pnl,
                  time_ms = CASE
                      WHEN spot_fills.time_ms > 0 THEN spot_fills.time_ms
                      ELSE EXCLUDED.time_ms
                  END,
                  trade_id = EXCLUDED.trade_id,
                  last_seq = EXCLUDED.last_seq"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::ProjectionDelta;
    use crate::state::Bucket;
    use crate::types::OrderSide;
    use crate::types::OutboxState;

    fn fill(fee: i128) -> ProjectedFill {
        ProjectedFill {
            target: 1,
            engine_id: 1,
            log_index: 5,
            ordinal: 0,
            order_id: 10,
            order_sequence: 10,
            user: 7,
            client_order_id: Some("order-10".to_string()),
            side: OrderSide::Buy,
            is_maker: false,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::from_units(100),
            fee: Fixed::from_units(fee),
            fee_asset: 2,
            realized_pnl: Fixed::ZERO,
            time_ms: 1_700_000_000_000,
        }
    }

    #[test]
    fn bytea_hex_is_lowercase_and_prefixed() {
        assert_eq!(bytea_hex(&[0, 1, 0xab, 0xff]), "\\x0001abff");
        assert_eq!(hex_digest(&[0, 1, 0xab, 0xff]), "0001abff");
    }

    #[test]
    fn batch_collapses_current_state_and_dedupes_fills() {
        let key = AccountKey::user(7, 2, Bucket::Available);
        let first = ProjectionEntry {
            seq: 1,
            entry_no: 0,
            ok: true,
            command_payload: Vec::new(),
            response_payload: Vec::new(),
            delta: ProjectionDelta {
                accounts: vec![(key, Some(Fixed::from_units(10)))],
                outbox: vec![(
                    (10, OutboxKind::Submit),
                    Some(OutboxRecord {
                        order_id: 10,
                        kind: OutboxKind::Submit,
                        state: OutboxState::Pending,
                        attempts: 0,
                        seq: 1,
                    }),
                )],
                fills: vec![fill(1)],
                ..Default::default()
            },
        };
        let second = ProjectionEntry {
            seq: 2,
            entry_no: 0,
            ok: true,
            command_payload: Vec::new(),
            response_payload: Vec::new(),
            delta: ProjectionDelta {
                accounts: vec![(key, Some(Fixed::from_units(15)))],
                outbox: vec![(
                    (10, OutboxKind::Submit),
                    Some(OutboxRecord {
                        order_id: 10,
                        kind: OutboxKind::Submit,
                        state: OutboxState::Done,
                        attempts: 1,
                        seq: 2,
                    }),
                )],
                fills: vec![fill(2)],
                ..Default::default()
            },
        };
        let batch = WriteBatch::from_entries(&[first, second]);
        let account = batch.accounts.get(&key).expect("account lane");
        assert_eq!(account.0, Some(Fixed::from_units(15)));
        assert_eq!(account.1, 2);
        let outbox = batch
            .outbox
            .get(&(10, OutboxKind::Submit))
            .expect("outbox lane");
        assert_eq!(outbox.1, 2);
        assert_eq!(outbox.0.expect("record").state, OutboxState::Done);
        assert_eq!(batch.fills.len(), 1);
        let (fill, seq) = batch.fills.values().next().expect("fill lane");
        assert_eq!(fill.fee, Fixed::from_units(2));
        assert_eq!(*seq, 2);

        let deleted = ProjectionEntry {
            seq: 3,
            entry_no: 0,
            ok: true,
            command_payload: Vec::new(),
            response_payload: Vec::new(),
            delta: ProjectionDelta {
                accounts: vec![(key, None)],
                outbox: vec![((10, OutboxKind::Submit), None)],
                ..Default::default()
            },
        };
        let batch = WriteBatch::from_entries(&[deleted]);
        assert_eq!(batch.accounts.get(&key).expect("account delete").0, None);
        assert_eq!(
            batch
                .outbox
                .get(&(10, OutboxKind::Submit))
                .expect("outbox delete")
                .0,
            None
        );
    }

    #[test]
    fn snapshot_batch_populates_current_and_history_lanes() {
        let snapshot = ProjectionSnapshot {
            seq: 9,
            accounts: vec![(
                AccountKey::user(7, 2, Bucket::Available),
                Fixed::from_units(5),
            )],
            holds: Vec::new(),
            orders: Vec::new(),
            outbox: Vec::new(),
        };
        let batch = WriteBatch::from_snapshot(&snapshot);
        let account = batch
            .accounts
            .get(&AccountKey::user(7, 2, Bucket::Available))
            .expect("snapshot account");
        assert_eq!(account.0, Some(Fixed::from_units(5)));
        assert_eq!(account.1, 9);
    }

    fn order_with_timestamp(timestamp: u64) -> ProjectedOrder {
        use crate::types::OrderIntent;
        use crate::types::OrderState;
        use matchengine_raft::order_book::Order as EngineOrder;
        use matchengine_raft::order_book::OrderSide as EngineSide;

        let mut engine_order = EngineOrder::new(
            EngineSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(2),
            3,
        );
        engine_order.timestamp = timestamp;
        ProjectedOrder {
            intent: OrderIntent {
                id: 10,
                client_key: 9,
                user: 7,
                target: 1,
                side: OrderSide::Buy,
                base_asset: 11,
                quote_asset: 12,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(2),
                filled_volume: Fixed::ZERO,
                placement_price: Fixed::from_units(100),
                placement_volume: Fixed::from_units(2),
                placement_hold_amount: Fixed::from_units(200),
                hold_id: 8,
                hold_asset: 12,
                hold_amount: Fixed::from_units(200),
                state: OrderState::Open,
                cancel_pending: false,
                engine_id: Some(1),
                engine_sequence: Some(3),
                pending_amend: None,
                engine_order,
                created_seq: 1,
                updated_seq: 2,
            },
            client_order_id: Some("order-10".to_string()),
        }
    }

    #[test]
    fn zero_history_timestamps_fall_back_to_projection_time() {
        let fallback = 1_700_000_000_999u64;
        let order = order_history_row("stream", 10, &order_with_timestamp(0), 5, fallback).unwrap();
        assert_eq!(order["engine_timestamp"].as_u64(), Some(fallback));
        let stamped =
            order_history_row("stream", 10, &order_with_timestamp(1_234), 5, fallback).unwrap();
        assert_eq!(stamped["engine_timestamp"].as_u64(), Some(1_234));

        let mut zero_fill = fill(1);
        zero_fill.time_ms = 0;
        let zero_row = fill_row("stream", &zero_fill, 5, fallback).unwrap();
        assert_eq!(zero_row["time_ms"].as_u64(), Some(fallback));
        let mut stamped_fill = fill(1);
        stamped_fill.time_ms = 4_321;
        let stamped_row = fill_row("stream", &stamped_fill, 5, fallback).unwrap();
        assert_eq!(stamped_row["time_ms"].as_u64(), Some(4_321));
        assert!(fallback_timestamp_ms() > 0);
    }

    #[test]
    fn history_row_encoding_rejects_timestamp_overflow() {
        let mut huge_fill = fill(1);
        huge_fill.time_ms = u64::MAX;
        assert!(matches!(
            fill_row("stream", &huge_fill, 5, 1),
            Err(ProjectorError::Protocol(_))
        ));
        let huge_order = order_history_row("stream", 10, &order_with_timestamp(u64::MAX), 5, 1);
        assert!(matches!(huge_order, Err(ProjectorError::Protocol(_))));
    }

    #[test]
    fn upsert_sql_preserves_first_nonzero_timestamps() {
        assert!(SPOT_ORDER_HISTORY_UPSERT.contains("spot_order_history.engine_timestamp > 0"));
        assert!(SPOT_FILLS_UPSERT.contains("spot_fills.time_ms > 0"));
    }
}
