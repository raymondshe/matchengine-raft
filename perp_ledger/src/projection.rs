//! Committed perp-ledger projection feed for the PostgreSQL history read model.
//!
//! The perp ledger keeps its own schema and release train. Its projection feed
//! captures append-only order, fill-leg and bridge-transfer history so the BFF
//! can serve `/fapi/v1/allOrders`, `/fapi/v1/userTrades` and `/fapi/v1/income`
//! after rows age out of the replicated retention windows.

use matchengine_raft::order_book::Fixed;
use serde::Deserialize;
use serde::Serialize;

use crate::types::AssetId;
use crate::types::BridgeTransfer;
use crate::types::InstrumentId;
use crate::types::OrderId;
use crate::types::OrderIntent;
use crate::types::OrderSide;
use crate::types::TargetId;
use crate::types::TransferId;
use crate::types::UserId;

/// One projected perp order row. `target` is resolved from the instrument at
/// capture time so a projector never has to look up ledger state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectedOrder {
    pub intent: OrderIntent,
    pub client_order_id: Option<String>,
    pub target: TargetId,
}

/// One user-facing perp fill leg.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectedFill {
    pub target: TargetId,
    pub engine_id: u64,
    pub log_index: u64,
    pub ordinal: u32,
    pub order_id: OrderId,
    pub order_sequence: u64,
    pub user: UserId,
    pub instrument: InstrumentId,
    pub client_order_id: Option<String>,
    pub side: OrderSide,
    pub is_maker: bool,
    pub price: Fixed,
    pub volume: Fixed,
    pub notional: Fixed,
    pub fee: Fixed,
    pub fee_asset: AssetId,
    pub realized_pnl: Fixed,
    pub time_ms: u64,
}

impl ProjectedFill {
    pub fn trade_id(&self) -> u64 {
        self.log_index
            .saturating_mul(1_000)
            .saturating_add(u64::from(self.ordinal))
    }
}

/// One applied command sequence's perp history delta.
///
/// All three vectors are append-only upserts. Orders and transfers may be
/// updated as their state changes; fills are immutable legs. Retention pruning
/// never emits tombstones for historical tables.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionDelta {
    pub orders: Vec<(OrderId, ProjectedOrder)>,
    pub fills: Vec<ProjectedFill>,
    pub transfers: Vec<(TransferId, BridgeTransfer)>,
}

impl ProjectionDelta {
    pub fn is_empty(&self) -> bool {
        self.orders.is_empty() && self.fills.is_empty() && self.transfers.is_empty()
    }

    pub fn sort(&mut self) {
        self.orders.sort_unstable_by_key(|(id, _)| *id);
        self.fills.sort_unstable_by_key(|fill| {
            (
                fill.target,
                fill.engine_id,
                fill.log_index,
                fill.ordinal,
                fill.order_id,
                fill.is_maker,
            )
        });
        self.transfers.sort_unstable_by_key(|(id, _)| *id);
    }
}

/// One committed ledger sequence ready for projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionEntry {
    pub seq: u64,
    pub entry_no: u32,
    pub ok: bool,
    pub command_payload: Vec<u8>,
    pub response_payload: Vec<u8>,
    pub delta: ProjectionDelta,
}

impl ProjectionEntry {
    pub fn payload_hash(&self) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&self.seq.to_le_bytes());
        hasher.update(&self.entry_no.to_le_bytes());
        hasher.update(&[u8::from(self.ok)]);
        hasher.update(&(self.command_payload.len() as u64).to_le_bytes());
        hasher.update(&self.command_payload);
        hasher.update(&(self.response_payload.len() as u64).to_le_bytes());
        hasher.update(&self.response_payload);
        *hasher.finalize().as_bytes()
    }
}

/// Retained authoritative history rows at one applied sequence. Used when a
/// projector starts behind the bounded journal floor and for tests. Fills are
/// not reconstructible from ledger state and are never deleted by a snapshot
/// resync; the projector keeps rows it has already received.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionSnapshot {
    pub seq: u64,
    pub orders: Vec<(OrderId, ProjectedOrder)>,
    pub transfers: Vec<(TransferId, BridgeTransfer)>,
}

impl ProjectionSnapshot {
    pub fn sort(&mut self) {
        self.orders.sort_unstable_by_key(|(id, _)| *id);
        self.transfers.sort_unstable_by_key(|(id, _)| *id);
    }

    pub fn apply_entry(&mut self, entry: &ProjectionEntry) {
        for (id, value) in &entry.delta.orders {
            match self.orders.binary_search_by_key(id, |(k, _)| *k) {
                Ok(index) => self.orders[index].1 = value.clone(),
                Err(index) => self.orders.insert(index, (*id, value.clone())),
            }
        }
        for (id, value) in &entry.delta.transfers {
            match self.transfers.binary_search_by_key(id, |(k, _)| *k) {
                Ok(index) => self.transfers[index].1 = value.clone(),
                Err(index) => self.transfers.insert(index, (*id, value.clone())),
            }
        }
        self.seq = entry.seq;
    }

    pub fn into_replace_delta(self) -> ProjectionDelta {
        ProjectionDelta {
            orders: self.orders,
            fills: Vec::new(),
            transfers: self.transfers,
        }
    }
}

/// One byte range of a postcard-encoded [`ProjectionSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionSnapshotChunk {
    pub seq: u64,
    pub offset: u64,
    pub next_offset: Option<u64>,
    pub total_len: u64,
    pub data: Vec<u8>,
}

/// One `ProjectionFeed` page returned by the perp ledger API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionFeedPage {
    pub after_seq: u64,
    pub head_seq: u64,
    pub floor_seq: u64,
    pub entries: Vec<ProjectionEntry>,
    pub snapshot: Option<ProjectionSnapshot>,
}

impl ProjectionFeedPage {
    pub fn is_up_to_date(&self) -> bool {
        self.snapshot.is_none() && self.entries.is_empty()
    }

    pub fn needs_snapshot(&self) -> bool {
        self.snapshot.is_none()
            && self.entries.is_empty()
            && (self.after_seq > self.head_seq || self.after_seq < self.floor_seq)
    }
}

/// SQL discriminator for an order side.
pub fn order_side_code(side: OrderSide) -> i16 {
    match side {
        OrderSide::Buy => 0,
        OrderSide::Sell => 1,
    }
}

/// Exact decimal string for a [`Fixed`] value.
pub fn fixed_decimal(value: Fixed) -> String {
    value.to_string()
}

/// Exact decimal string for an unsigned 128-bit id column.
pub fn id_decimal(id: u128) -> String {
    id.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::BridgeDirection;
    use crate::types::BridgeState;
    use crate::types::OrderState;
    use crate::types::PendingAmend;
    use matchengine_raft::order_book::Order as EngineOrder;
    use matchengine_raft::order_book::OrderSide as EngineSide;

    fn order_intent(id: OrderId) -> OrderIntent {
        OrderIntent {
            id,
            client_key: 9,
            user: 7,
            instrument: 1,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(2),
            filled_volume: Fixed::ZERO,
            reduce_only: false,
            leverage: 5,
            hold_id: 8,
            hold_asset: 3,
            hold_amount: Fixed::from_units(40),
            state: OrderState::Open,
            cancel_pending: false,
            pending_amend: Some(PendingAmend {
                new_price: Fixed::from_units(101),
                new_volume: Fixed::from_units(1),
                target_hold: Fixed::from_units(20),
                previous_price: Fixed::from_units(100),
                previous_volume: Fixed::from_units(2),
                previous_hold: Fixed::from_units(40),
                delta_hold: Fixed::ZERO,
                release_pending: Fixed::from_units(20),
            }),
            engine_id: Some(1),
            engine_sequence: Some(3),
            cell: 0,
            decision_id: None,
            engine_order: EngineOrder::new(
                EngineSide::Buy,
                Fixed::from_units(100),
                Fixed::from_units(2),
                3,
            ),
            created_seq: 1,
            updated_seq: 2,
        }
    }

    fn transfer(id: TransferId) -> BridgeTransfer {
        BridgeTransfer {
            transfer_id: id,
            user: 7,
            asset: 3,
            amount: Fixed::from_units(10),
            direction: BridgeDirection::Deposit,
            state: BridgeState::Complete,
            reason: String::new(),
            created_ms: 1_700_000_000_000,
            updated_ms: 1_700_000_000_001,
            updated_seq: 4,
        }
    }

    fn fill() -> ProjectedFill {
        ProjectedFill {
            target: 1,
            engine_id: 2,
            log_index: 9,
            ordinal: 1,
            order_id: 10,
            order_sequence: 3,
            user: 7,
            instrument: 1,
            client_order_id: Some("c".to_string()),
            side: OrderSide::Sell,
            is_maker: true,
            price: Fixed::from_units(101),
            volume: Fixed::from_units(1),
            notional: Fixed::from_units(101),
            fee: Fixed::from_raw(101_000_000_000_000_000),
            fee_asset: 3,
            realized_pnl: Fixed::from_units(-5),
            time_ms: 1_700_000_000_123,
        }
    }

    #[test]
    fn delta_sort_and_helpers_are_stable() {
        let mut delta = ProjectionDelta {
            orders: vec![
                (
                    2,
                    ProjectedOrder {
                        intent: order_intent(2),
                        client_order_id: None,
                        target: 1,
                    },
                ),
                (
                    1,
                    ProjectedOrder {
                        intent: order_intent(1),
                        client_order_id: Some("c".to_string()),
                        target: 1,
                    },
                ),
            ],
            fills: vec![
                fill(),
                ProjectedFill {
                    log_index: 1,
                    ..fill()
                },
            ],
            transfers: vec![(2, transfer(2)), (1, transfer(1))],
        };
        delta.sort();
        assert_eq!(delta.orders[0].0, 1);
        assert_eq!(delta.fills[0].log_index, 1);
        assert_eq!(delta.transfers[0].0, 1);
        assert!(!delta.is_empty());
        assert!(ProjectionDelta::default().is_empty());
        assert_eq!(order_side_code(OrderSide::Buy), 0);
        assert_eq!(order_side_code(OrderSide::Sell), 1);
        assert_eq!(fixed_decimal(Fixed::from_units(150)), "150");
        assert_eq!(id_decimal(u128::MAX), u128::MAX.to_string());
        assert_eq!(fill().trade_id(), 9_001);
    }

    #[test]
    fn entry_payload_hash_is_sensitive_and_snapshot_folds_latest_rows() {
        let entry = ProjectionEntry {
            seq: 1,
            entry_no: 0,
            ok: true,
            command_payload: vec![1, 2],
            response_payload: vec![3],
            delta: ProjectionDelta {
                orders: vec![(
                    10,
                    ProjectedOrder {
                        intent: order_intent(10),
                        client_order_id: Some("c".to_string()),
                        target: 1,
                    },
                )],
                fills: vec![fill()],
                transfers: vec![(20, transfer(20))],
            },
        };
        let hash = entry.payload_hash();
        assert_eq!(hash, entry.clone().payload_hash());
        let mut changed = entry.clone();
        changed.ok = false;
        assert_ne!(hash, changed.payload_hash());
        let mut changed = entry.clone();
        changed.seq = 2;
        assert_ne!(hash, changed.payload_hash());
        let mut changed = entry.clone();
        changed.command_payload.push(9);
        assert_ne!(hash, changed.payload_hash());

        let mut snapshot = ProjectionSnapshot {
            seq: 0,
            orders: Vec::new(),
            transfers: Vec::new(),
        };
        snapshot.apply_entry(&entry);
        assert_eq!(snapshot.seq, 1);
        assert_eq!(snapshot.orders.len(), 1);
        assert_eq!(snapshot.transfers.len(), 1);
        let mut updated = entry.clone();
        updated.seq = 2;
        updated.delta.orders[0].1.intent.filled_volume = Fixed::from_units(1);
        updated.delta.transfers[0].1.state = BridgeState::Failed;
        snapshot.apply_entry(&updated);
        assert_eq!(snapshot.seq, 2);
        assert_eq!(
            snapshot.orders[0].1.intent.filled_volume,
            Fixed::from_units(1)
        );
        assert_eq!(snapshot.transfers[0].1.state, BridgeState::Failed);
        let replacement = snapshot.clone().into_replace_delta();
        assert!(replacement.fills.is_empty());
        assert_eq!(replacement.orders.len(), 1);
        assert_eq!(replacement.transfers.len(), 1);
        assert!(
            ProjectionFeedPage {
                after_seq: 2,
                head_seq: 2,
                floor_seq: 0,
                entries: Vec::new(),
                snapshot: None,
            }
            .is_up_to_date()
        );
    }
}
