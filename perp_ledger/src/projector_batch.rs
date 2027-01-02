//! Batched PostgreSQL writes for the perp history projection.
//!
//! This mirrors the spot projector: a bounded page accumulator feeds per-table
//! row lanes, repeated keys collapse to their final row/sequence, and each lane
//! is committed with one JSONB-recordset statement plus the checkpoint. Perp
//! history tables are append-only upserts, so there are no current-state
//! delete lanes here.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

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
use crate::projection::fixed_decimal;
use crate::projection::id_decimal;
use crate::projection::order_side_code;
use crate::projector::ProjectorError;
use crate::types::BridgeTransfer;
use crate::types::OrderId;
use crate::types::TargetId;
use crate::types::TransferId;

const JSON_BATCH_ROWS: usize = 500;

type FillRowKey = (TargetId, u64, u64, u32, OrderId);

#[derive(Default)]
pub(crate) struct WriteBatch {
    orders: BTreeMap<OrderId, (ProjectedOrder, u64)>,
    fills: BTreeMap<FillRowKey, (ProjectedFill, u64)>,
    transfers: BTreeMap<TransferId, (BridgeTransfer, u64)>,
}

impl WriteBatch {
    fn from_entries(entries: &[ProjectionEntry]) -> Self {
        let mut batch = Self::default();
        for entry in entries {
            let seq = entry.seq;
            for (id, value) in &entry.delta.orders {
                batch.orders.insert(*id, (value.clone(), seq));
            }
            for fill in &entry.delta.fills {
                batch.fills.insert(fill_row_key(fill), (fill.clone(), seq));
            }
            for (id, value) in &entry.delta.transfers {
                batch.transfers.insert(*id, (value.clone(), seq));
            }
        }
        batch
    }

    fn from_snapshot(snapshot: &ProjectionSnapshot) -> Self {
        let seq = snapshot.seq;
        let mut batch = Self::default();
        for (id, value) in &snapshot.orders {
            batch.orders.insert(*id, (value.clone(), seq));
        }
        for (id, value) in &snapshot.transfers {
            batch.transfers.insert(*id, (value.clone(), seq));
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

/// Projection-time fallback for deterministic ledger paths that create an
/// order or fill without an intake timestamp.
fn fallback_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |elapsed| {
            u64::try_from(elapsed.as_millis())
                .unwrap_or(u64::MAX)
                .max(1)
        })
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
    let leverage = i32::try_from(intent.leverage).map_err(|_| {
        ProjectorError::Protocol(format!("leverage {} exceeds integer", intent.leverage))
    })?;
    Ok(json!({
        "stream": stream,
        "order_id": id_decimal(order_id),
        "user_id": intent.user.to_string(),
        "target_id": projected.target.to_string(),
        "instrument_id": intent.instrument.to_string(),
        "client_key": id_decimal(intent.client_key),
        "side": order_side_code(intent.side),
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
        "leverage": leverage,
        "reduce_only": intent.reduce_only,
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
        "instrument_id": fill.instrument.to_string(),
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

fn transfer_row(
    stream: &str,
    transfer: &BridgeTransfer,
    seq: u64,
) -> Result<Value, ProjectorError> {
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
    Ok(json!({
        "stream": stream,
        "transfer_id": id_decimal(transfer.transfer_id),
        "user_id": transfer.user.to_string(),
        "asset_id": i64::from(transfer.asset),
        "amount": fixed_decimal(transfer.amount),
        "direction": transfer.direction.as_str(),
        "state": transfer.state.as_str(),
        "reason": transfer.reason.as_str(),
        "created_ms": created_ms,
        "updated_ms": updated_ms,
        "updated_seq": seq_i64(transfer.updated_seq)?,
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
            ProjectorError::Protocol(format!("encode perp projection batch: {error}"))
        })?;
        affected += transaction.execute(sql, &[&payload]).await?;
    }
    Ok(affected)
}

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
                "duplicate perp projection entry at {stream} seq {} entry {}",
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
    let inserted = execute_json_rows(transaction, PERP_JOURNAL_UPSERT, &journal_rows).await?;
    if inserted < entries.len() as u64 {
        let mut seqs: Vec<i64> = expected.keys().map(|(seq, _)| *seq).collect();
        seqs.sort_unstable();
        seqs.dedup();
        let existing = transaction
            .query(
                "SELECT ledger_seq, entry_no, encode(payload_hash, 'hex')\n\
                 FROM perp_ledger_journal\n\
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
                    "perp ledger journal payload hash mismatch at {stream} seq {} entry {}",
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
                "perp ledger journal batch accounting mismatch at {stream}: inserted {inserted}, \
                 existing {conflicts}, expected {}",
                entries.len()
            )));
        }
    }
    execute_json_rows(transaction, PERP_ENTRIES_INSERT, &entry_rows).await?;
    Ok(())
}

async fn write_rows(
    transaction: &Transaction<'_>,
    stream: &str,
    batch: &WriteBatch,
) -> Result<(), ProjectorError> {
    let fallback_ms = fallback_timestamp_ms();
    let mut order_rows = Vec::with_capacity(batch.orders.len());
    for (order_id, (projected, seq)) in &batch.orders {
        order_rows.push(order_history_row(
            stream,
            *order_id,
            projected,
            *seq,
            fallback_ms,
        )?);
    }
    execute_json_rows(transaction, PERP_ORDER_HISTORY_UPSERT, &order_rows).await?;

    let mut fill_rows = Vec::with_capacity(batch.fills.len());
    for (fill, seq) in batch.fills.values() {
        fill_rows.push(fill_row(stream, fill, *seq, fallback_ms)?);
    }
    execute_json_rows(transaction, PERP_FILLS_UPSERT, &fill_rows).await?;

    let mut transfer_rows = Vec::with_capacity(batch.transfers.len());
    for (transfer, seq) in batch.transfers.values() {
        transfer_rows.push(transfer_row(stream, transfer, *seq)?);
    }
    execute_json_rows(transaction, PERP_TRANSFERS_UPSERT, &transfer_rows).await?;
    Ok(())
}

/// Perp history is append-only: a snapshot merges retained rows without
/// deleting older history. Fills are never included in a snapshot.
pub(crate) async fn replace_stream(
    transaction: &Transaction<'_>,
    stream: &str,
    snapshot: &ProjectionSnapshot,
) -> Result<(), ProjectorError> {
    let batch = WriteBatch::from_snapshot(snapshot);
    write_rows(transaction, stream, &batch).await
}

const PERP_JOURNAL_UPSERT: &str = r#"INSERT INTO perp_ledger_journal
    (stream, ledger_seq, entry_no, payload_hash)
    SELECT stream, ledger_seq, entry_no, payload_hash
    FROM jsonb_populate_recordset(NULL::perp_ledger_journal, $1::text::jsonb)
    ON CONFLICT (stream, ledger_seq, entry_no) DO NOTHING"#;

const PERP_ENTRIES_INSERT: &str = r#"INSERT INTO perp_ledger_entries
    (stream, ledger_seq, entry_no, ok, command_payload, response_payload)
    SELECT stream, ledger_seq, entry_no, ok, command_payload, response_payload
    FROM jsonb_populate_recordset(NULL::perp_ledger_entries, $1::text::jsonb)
    ON CONFLICT (stream, ledger_seq, entry_no) DO NOTHING"#;

const PERP_ORDER_HISTORY_UPSERT: &str = r#"INSERT INTO perp_order_history
    (stream, order_id, user_id, target_id, instrument_id, client_key, side,
     price, volume, filled_volume, state, cancel_pending, pending_amend,
     engine_id, engine_sequence, client_order_id, engine_timestamp, order_kind,
     post_only, time_in_force, stop_price, display_volume, volume_unit,
     requested_volume, leverage, reduce_only, created_seq, updated_seq, last_seq)
    SELECT stream, order_id, user_id, target_id, instrument_id, client_key, side,
           price, volume, filled_volume, state, cancel_pending, pending_amend,
           engine_id, engine_sequence, client_order_id, engine_timestamp, order_kind,
           post_only, time_in_force, stop_price, display_volume, volume_unit,
           requested_volume, leverage, reduce_only, created_seq, updated_seq, last_seq
    FROM jsonb_populate_recordset(NULL::perp_order_history, $1::text::jsonb)
    ON CONFLICT (stream, order_id) DO UPDATE
    SET user_id = EXCLUDED.user_id, target_id = EXCLUDED.target_id,
        instrument_id = EXCLUDED.instrument_id, client_key = EXCLUDED.client_key,
        side = EXCLUDED.side, price = EXCLUDED.price, volume = EXCLUDED.volume,
        filled_volume = EXCLUDED.filled_volume, state = EXCLUDED.state,
        cancel_pending = EXCLUDED.cancel_pending,
        pending_amend = EXCLUDED.pending_amend, engine_id = EXCLUDED.engine_id,
        engine_sequence = EXCLUDED.engine_sequence,
        client_order_id = EXCLUDED.client_order_id,
        engine_timestamp = CASE
            WHEN perp_order_history.engine_timestamp > 0
            THEN perp_order_history.engine_timestamp
            ELSE EXCLUDED.engine_timestamp
        END,
        order_kind = EXCLUDED.order_kind, post_only = EXCLUDED.post_only,
        time_in_force = EXCLUDED.time_in_force, stop_price = EXCLUDED.stop_price,
        display_volume = EXCLUDED.display_volume, volume_unit = EXCLUDED.volume_unit,
        requested_volume = EXCLUDED.requested_volume, leverage = EXCLUDED.leverage,
        reduce_only = EXCLUDED.reduce_only, created_seq = EXCLUDED.created_seq,
        updated_seq = EXCLUDED.updated_seq, last_seq = EXCLUDED.last_seq"#;

const PERP_FILLS_UPSERT: &str = r#"INSERT INTO perp_fills
    (stream, target_id, engine_id, log_index, ordinal, order_id, order_sequence,
     user_id, instrument_id, client_order_id, side, is_maker, price, volume,
     notional, fee, fee_asset, realized_pnl, time_ms, trade_id, last_seq)
    SELECT stream, target_id, engine_id, log_index, ordinal, order_id, order_sequence,
           user_id, instrument_id, client_order_id, side, is_maker, price, volume,
           notional, fee, fee_asset, realized_pnl, time_ms, trade_id, last_seq
    FROM jsonb_populate_recordset(NULL::perp_fills, $1::text::jsonb)
    ON CONFLICT (stream, target_id, engine_id, log_index, ordinal, order_id)
    DO UPDATE SET order_sequence = EXCLUDED.order_sequence,
                  instrument_id = EXCLUDED.instrument_id,
                  client_order_id = EXCLUDED.client_order_id,
                  is_maker = EXCLUDED.is_maker, fee = EXCLUDED.fee,
                  fee_asset = EXCLUDED.fee_asset, realized_pnl = EXCLUDED.realized_pnl,
                  time_ms = CASE
                      WHEN perp_fills.time_ms > 0 THEN perp_fills.time_ms
                      ELSE EXCLUDED.time_ms
                  END,
                  trade_id = EXCLUDED.trade_id,
                  last_seq = EXCLUDED.last_seq"#;

const PERP_TRANSFERS_UPSERT: &str = r#"INSERT INTO perp_transfers
    (stream, transfer_id, user_id, asset_id, amount, direction, state, reason,
     created_ms, updated_ms, updated_seq, last_seq)
    SELECT stream, transfer_id, user_id, asset_id, amount, direction, state, reason,
           created_ms, updated_ms, updated_seq, last_seq
    FROM jsonb_populate_recordset(NULL::perp_transfers, $1::text::jsonb)
    ON CONFLICT (stream, transfer_id) DO UPDATE
    SET user_id = EXCLUDED.user_id, asset_id = EXCLUDED.asset_id,
        amount = EXCLUDED.amount, direction = EXCLUDED.direction,
        state = EXCLUDED.state, reason = EXCLUDED.reason,
        created_ms = EXCLUDED.created_ms, updated_ms = EXCLUDED.updated_ms,
        updated_seq = EXCLUDED.updated_seq, last_seq = EXCLUDED.last_seq"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::ProjectionDelta;
    use crate::types::BridgeDirection;
    use crate::types::BridgeState;
    use crate::types::OrderSide;
    use matchengine_raft::order_book::Fixed;

    fn fill(fee: i128) -> ProjectedFill {
        ProjectedFill {
            target: 1,
            engine_id: 1,
            log_index: 5,
            ordinal: 0,
            order_id: 10,
            order_sequence: 10,
            user: 7,
            instrument: 1,
            client_order_id: Some("perp-10".to_string()),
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

    fn transfer(state: BridgeState) -> BridgeTransfer {
        BridgeTransfer {
            transfer_id: 30,
            user: 7,
            asset: 2,
            amount: Fixed::from_units(25),
            direction: BridgeDirection::Deposit,
            state,
            reason: String::new(),
            created_ms: 1_700_000_000_000,
            updated_ms: 1_700_000_000_100,
            updated_seq: 1,
        }
    }

    #[test]
    fn bytea_hex_is_lowercase_and_prefixed() {
        assert_eq!(bytea_hex(&[0, 1, 0xab, 0xff]), "\\x0001abff");
        assert_eq!(hex_digest(&[0, 1, 0xab, 0xff]), "0001abff");
    }

    #[test]
    fn batch_dedupes_fills_and_transfers_with_the_last_sequence() {
        let first = ProjectionEntry {
            seq: 1,
            entry_no: 0,
            ok: true,
            command_payload: Vec::new(),
            response_payload: Vec::new(),
            delta: ProjectionDelta {
                fills: vec![fill(1)],
                transfers: vec![(30, transfer(BridgeState::SpotSourceApplied))],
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
                fills: vec![fill(2)],
                transfers: vec![(30, transfer(BridgeState::Complete))],
                ..Default::default()
            },
        };
        let batch = WriteBatch::from_entries(&[first, second]);
        assert_eq!(batch.fills.len(), 1);
        let (fill, seq) = batch.fills.values().next().expect("fill lane");
        assert_eq!(fill.fee, Fixed::from_units(2));
        assert_eq!(*seq, 2);
        assert_eq!(batch.transfers.len(), 1);
        let (transfer, seq) = batch.transfers.values().next().expect("transfer lane");
        assert_eq!(transfer.state, BridgeState::Complete);
        assert_eq!(*seq, 2);
    }

    #[test]
    fn snapshot_batch_populates_append_only_lanes() {
        let snapshot = ProjectionSnapshot {
            seq: 9,
            orders: Vec::new(),
            transfers: vec![(30, transfer(BridgeState::Complete))],
        };
        let batch = WriteBatch::from_snapshot(&snapshot);
        let (transfer, seq) = batch.transfers.values().next().expect("transfer lane");
        assert_eq!(transfer.transfer_id, 30);
        assert_eq!(*seq, 9);
    }

    fn order_with_timestamp(timestamp: u64) -> ProjectedOrder {
        use crate::types::OrderIntent;
        use crate::types::OrderState;
        use matchengine_raft::order_book::Order as EngineOrder;
        use matchengine_raft::order_book::OrderSide as EngineSide;

        let mut engine_order = EngineOrder::new(
            EngineSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(1),
            3,
        );
        engine_order.timestamp = timestamp;
        ProjectedOrder {
            target: 1,
            client_order_id: Some("perp-10".to_string()),
            intent: OrderIntent {
                id: 10,
                client_key: 9,
                user: 7,
                instrument: 1,
                side: OrderSide::Buy,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(1),
                filled_volume: Fixed::ZERO,
                reduce_only: false,
                leverage: 10,
                hold_id: 11,
                hold_asset: 2,
                hold_amount: Fixed::from_units(10),
                state: OrderState::Open,
                cancel_pending: false,
                pending_amend: None,
                engine_id: Some(1),
                engine_sequence: Some(3),
                cell: 0,
                decision_id: None,
                engine_order,
                created_seq: 1,
                updated_seq: 2,
            },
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
        assert!(PERP_ORDER_HISTORY_UPSERT.contains("perp_order_history.engine_timestamp > 0"));
        assert!(PERP_FILLS_UPSERT.contains("perp_fills.time_ms > 0"));
    }
}
