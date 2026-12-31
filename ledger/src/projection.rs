//! Committed ledger projection feed and PostgreSQL row types.
//!
//! The ledger state machine records one [`ProjectionEntry`] per applied
//! command sequence. Each entry carries the exact row changes made by that
//! command (upserts and tombstones) plus the versioned command/response
//! payload. A projector writes a page of entries and its checkpoint in one
//! PostgreSQL transaction and is idempotent by `(stream, ledger_seq, entry_no)`.
//!
//! A projector that starts after the ledger's bounded in-memory journal floor
//! receives a [`ProjectionSnapshot`] instead. The snapshot is written as a
//! full per-stream replacement in one transaction with the checkpoint.

use matchengine_raft::order_book::Fixed;
use serde::Deserialize;
use serde::Serialize;

use crate::state::AccountKey;
use crate::state::AccountOwner;
use crate::state::Bucket;
use crate::state::Hold;
use crate::types::AccountView;
use crate::types::AssetId;
use crate::types::FillKey;
use crate::types::HoldId;
use crate::types::OrderId;
use crate::types::OrderIntent;
use crate::types::OrderSide;
use crate::types::OutboxKind;
use crate::types::OutboxRecord;
use crate::types::TargetId;
use crate::types::UserId;

/// Durable client order id enclosed with an order projection row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectedOrder {
    pub intent: OrderIntent,
    pub client_order_id: Option<String>,
}

/// One user-facing fill leg captured for durable trade history.
///
/// Spot and perp fills are stored one row per participating order (so a
/// same-shard fill emits two rows, while a cross-shard routed fill emits one
/// row on each shard). `order_sequence` is the engine sequence at fill time
/// and `side` is the local order's side. `time_ms` follows the existing BFF
/// contract: the taker order's intake timestamp, shared by both legs when
/// both are present.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectedFill {
    pub target: TargetId,
    pub engine_id: u64,
    pub log_index: u64,
    pub ordinal: u32,
    pub order_id: OrderId,
    pub order_sequence: u64,
    pub user: UserId,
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
    pub fn fill_key(&self) -> FillKey {
        (self.target, self.engine_id, self.log_index, self.ordinal)
    }

    pub fn trade_id(&self) -> u64 {
        self.log_index
            .saturating_mul(1_000)
            .saturating_add(u64::from(self.ordinal))
    }
}

/// One applied command sequence's projection delta.
///
/// A `Some` row is an upsert of the authoritative ledger row at the end of the
/// sequence; `None` is a delete. `order_history` contains append-only upserts
/// of every order touched by the sequence, including the final row captured
/// when retention prunes an order. `fills` contains fill legs applied by the
/// sequence. Entries are sorted for deterministic transaction plans and test
/// comparisons.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionDelta {
    pub accounts: Vec<(AccountKey, Option<Fixed>)>,
    pub holds: Vec<(HoldId, Option<Hold>)>,
    pub orders: Vec<(OrderId, Option<ProjectedOrder>)>,
    pub outbox: Vec<((OrderId, OutboxKind), Option<OutboxRecord>)>,
    /// Append-only history upserts. Never contains tombstones: retention
    /// deletes from the current-state table, not from historical order reads.
    pub order_history: Vec<(OrderId, ProjectedOrder)>,
    /// Append-only user fill legs.
    pub fills: Vec<ProjectedFill>,
}

impl ProjectedFill {
    fn sort_key(&self) -> (TargetId, u64, u64, u32, OrderId, bool) {
        (
            self.target,
            self.engine_id,
            self.log_index,
            self.ordinal,
            self.order_id,
            self.is_maker,
        )
    }
}

impl ProjectionDelta {
    pub fn is_empty(&self) -> bool {
        self.accounts.is_empty()
            && self.holds.is_empty()
            && self.orders.is_empty()
            && self.outbox.is_empty()
            && self.order_history.is_empty()
            && self.fills.is_empty()
    }

    pub fn sort(&mut self) {
        self.accounts.sort_unstable_by_key(|(key, _)| *key);
        self.holds.sort_unstable_by_key(|(id, _)| *id);
        self.orders.sort_unstable_by_key(|(id, _)| *id);
        self.outbox.sort_unstable_by_key(|(key, _)| *key);
        self.order_history.sort_unstable_by_key(|(id, _)| *id);
        self.fills.sort_unstable_by_key(ProjectedFill::sort_key);
    }
}

/// One committed ledger sequence ready for projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionEntry {
    pub seq: u64,
    /// Sub-entry ordinal. Kept explicit so the SQL journal key is
    /// `(stream, ledger_seq, entry_no)` from the first slice.
    pub entry_no: u32,
    pub ok: bool,
    pub command_payload: Vec<u8>,
    pub response_payload: Vec<u8>,
    pub delta: ProjectionDelta,
}

impl ProjectionEntry {
    /// Stable journal payload hash used to reject a same-sequence conflict.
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

/// Complete authoritative projection rows at one applied sequence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionSnapshot {
    pub seq: u64,
    pub accounts: Vec<(AccountKey, Fixed)>,
    pub holds: Vec<(HoldId, Hold)>,
    pub orders: Vec<(OrderId, ProjectedOrder)>,
    pub outbox: Vec<((OrderId, OutboxKind), OutboxRecord)>,
}

impl ProjectionSnapshot {
    /// Sorts every row collection by its stable key. Snapshot capture can copy
    /// the rows under the state lock and do this O(n log n) work afterwards.
    pub fn sort(&mut self) {
        self.accounts.sort_unstable_by_key(|(key, _)| *key);
        self.holds.sort_unstable_by_key(|(id, _)| *id);
        self.orders.sort_unstable_by_key(|(id, _)| *id);
        self.outbox.sort_unstable_by_key(|(key, _)| *key);
    }

    /// Folds a delta page into this snapshot for in-memory validation/tests.
    pub fn apply_entry(&mut self, entry: &ProjectionEntry) {
        for (key, value) in &entry.delta.accounts {
            match value {
                Some(balance) => match self.accounts.binary_search_by_key(key, |(k, _)| *k) {
                    Ok(index) => self.accounts[index].1 = *balance,
                    Err(index) => self.accounts.insert(index, (*key, *balance)),
                },
                None => {
                    if let Ok(index) = self.accounts.binary_search_by_key(key, |(k, _)| *k) {
                        self.accounts.remove(index);
                    }
                }
            }
        }
        for (id, value) in &entry.delta.holds {
            match value {
                Some(hold) => match self.holds.binary_search_by_key(id, |(k, _)| *k) {
                    Ok(index) => self.holds[index].1 = *hold,
                    Err(index) => self.holds.insert(index, (*id, *hold)),
                },
                None => {
                    if let Ok(index) = self.holds.binary_search_by_key(id, |(k, _)| *k) {
                        self.holds.remove(index);
                    }
                }
            }
        }
        for (id, value) in &entry.delta.orders {
            match value {
                Some(order) => match self.orders.binary_search_by_key(id, |(k, _)| *k) {
                    Ok(index) => self.orders[index].1 = order.clone(),
                    Err(index) => self.orders.insert(index, (*id, order.clone())),
                },
                None => {
                    if let Ok(index) = self.orders.binary_search_by_key(id, |(k, _)| *k) {
                        self.orders.remove(index);
                    }
                }
            }
        }
        for (key, value) in &entry.delta.outbox {
            match value {
                Some(record) => match self.outbox.binary_search_by_key(key, |(k, _)| *k) {
                    Ok(index) => self.outbox[index].1 = *record,
                    Err(index) => self.outbox.insert(index, (*key, *record)),
                },
                None => {
                    if let Ok(index) = self.outbox.binary_search_by_key(key, |(k, _)| *k) {
                        self.outbox.remove(index);
                    }
                }
            }
        }
        self.seq = entry.seq;
    }

    /// Converts the snapshot into a delta that replaces the whole stream.
    pub fn into_replace_delta(self) -> ProjectionDelta {
        ProjectionDelta {
            accounts: self
                .accounts
                .into_iter()
                .map(|(k, v)| (k, Some(v)))
                .collect(),
            holds: self.holds.into_iter().map(|(k, v)| (k, Some(v))).collect(),
            orders: self.orders.into_iter().map(|(k, v)| (k, Some(v))).collect(),
            outbox: self.outbox.into_iter().map(|(k, v)| (k, Some(v))).collect(),
            order_history: Vec::new(),
            fills: Vec::new(),
        }
    }
}

/// One byte range of a postcard-encoded [`ProjectionSnapshot`]. A projector
/// accumulates chunks until `next_offset` is `None`, decodes the complete
/// snapshot, and then replaces the current-state tables in one transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionSnapshotChunk {
    pub seq: u64,
    pub offset: u64,
    pub next_offset: Option<u64>,
    pub total_len: u64,
    pub data: Vec<u8>,
}

/// One `ProjectionFeed` page returned by the ledger API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionFeedPage {
    /// The checkpoint the caller requested entries after.
    pub after_seq: u64,
    /// Applied ledger sequence at read time.
    pub head_seq: u64,
    /// Lowest sequence below which only a full snapshot is available.
    pub floor_seq: u64,
    /// Committed entries with `seq > after_seq`, sorted by sequence.
    pub entries: Vec<ProjectionEntry>,
    /// Present when the caller is behind the journal floor or ahead of the
    /// ledger (for example after a rebuild/mismatch). It replaces the stream.
    pub snapshot: Option<ProjectionSnapshot>,
}

impl ProjectionFeedPage {
    pub fn is_up_to_date(&self) -> bool {
        self.snapshot.is_none() && self.entries.is_empty()
    }

    /// True when the caller is outside the journal window and needs the
    /// chunked snapshot RPC before it can apply more entries.
    pub fn needs_snapshot(&self) -> bool {
        self.snapshot.is_none()
            && self.entries.is_empty()
            && (self.after_seq > self.head_seq || self.after_seq < self.floor_seq)
    }
}

/// SQL `owner_kind` discriminator for an account owner.
pub const OWNER_USER: i16 = 0;
pub const OWNER_EXTERNAL: i16 = 1;
pub const OWNER_SUSPENSE: i16 = 2;
pub const OWNER_FEE: i16 = 3;
pub const OWNER_CLEARING: i16 = 4;
pub const OWNER_STRATEGY: i16 = 5;

/// SQL columns identifying an account balance row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccountColumns {
    pub owner_kind: i16,
    pub owner_user: u64,
    pub strategy_id: u64,
    pub asset_id: i64,
    pub bucket: i16,
}

/// Maps an `AccountKey` to stable SQL columns.
pub fn account_columns(key: &AccountKey) -> AccountColumns {
    let (owner_kind, owner_user, strategy_id) = match key.owner {
        AccountOwner::User(user) => (OWNER_USER, user, 0),
        AccountOwner::External => (OWNER_EXTERNAL, 0, 0),
        AccountOwner::Suspense => (OWNER_SUSPENSE, 0, 0),
        AccountOwner::Fee => (OWNER_FEE, 0, 0),
        AccountOwner::Clearing => (OWNER_CLEARING, 0, 0),
        AccountOwner::Strategy { user, strategy_id } => (OWNER_STRATEGY, user, strategy_id),
    };
    AccountColumns {
        owner_kind,
        owner_user,
        strategy_id,
        asset_id: i64::from(key.asset),
        bucket: match key.bucket {
            Bucket::Available => 0,
            Bucket::Held => 1,
        },
    }
}

/// SQL discriminator for an order side.
pub fn order_side_code(side: OrderSide) -> i16 {
    match side {
        OrderSide::Buy => 0,
        OrderSide::Sell => 1,
    }
}

/// SQL discriminator for an outbox record kind.
pub fn outbox_kind_code(kind: OutboxKind) -> i16 {
    match kind {
        OutboxKind::Submit => 0,
        OutboxKind::Cancel => 1,
        OutboxKind::Amend => 2,
    }
}

/// Exact decimal string for a [`Fixed`] value (never float).
pub fn fixed_decimal(value: Fixed) -> String {
    value.to_string()
}

/// Exact decimal string for an unsigned 128-bit id column (`NUMERIC(39,0)`).
pub fn id_decimal(id: u128) -> String {
    id.to_string()
}

/// Normalizes a best-effort projection row view for tests/tools.
pub fn account_view_from_balance(available: Fixed, held: Fixed, seq: u64) -> AccountView {
    AccountView {
        available,
        held,
        seq,
    }
}

#[cfg(test)]
mod tests {
    use matchengine_raft::order_book::Fixed;
    use matchengine_raft::order_book::Order;
    use matchengine_raft::order_book::OrderSide as EngineSide;

    use super::*;
    use crate::state::AccountKey;
    use crate::types::OrderState;

    fn order_intent(id: OrderId) -> OrderIntent {
        OrderIntent {
            id,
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
            engine_order: Order::new(
                EngineSide::Buy,
                Fixed::from_units(100),
                Fixed::from_units(2),
                3,
            ),
            created_seq: 1,
            updated_seq: 2,
        }
    }

    #[test]
    fn account_columns_cover_every_owner_variant() {
        let user = account_columns(&AccountKey {
            owner: AccountOwner::User(42),
            asset: 3,
            bucket: Bucket::Held,
        });
        assert_eq!(
            user,
            AccountColumns {
                owner_kind: OWNER_USER,
                owner_user: 42,
                strategy_id: 0,
                asset_id: 3,
                bucket: 1,
            }
        );
        assert_eq!(
            account_columns(&AccountKey {
                owner: AccountOwner::External,
                asset: 1,
                bucket: Bucket::Available,
            })
            .owner_kind,
            OWNER_EXTERNAL
        );
        assert_eq!(
            account_columns(&AccountKey {
                owner: AccountOwner::Suspense,
                asset: 1,
                bucket: Bucket::Available,
            })
            .owner_kind,
            OWNER_SUSPENSE
        );
        assert_eq!(
            account_columns(&AccountKey {
                owner: AccountOwner::Fee,
                asset: 1,
                bucket: Bucket::Available,
            })
            .owner_kind,
            OWNER_FEE
        );
        assert_eq!(
            account_columns(&AccountKey {
                owner: AccountOwner::Clearing,
                asset: 1,
                bucket: Bucket::Available,
            })
            .owner_kind,
            OWNER_CLEARING
        );
        let strategy = account_columns(&AccountKey {
            owner: AccountOwner::Strategy {
                user: 9,
                strategy_id: 77,
            },
            asset: 2,
            bucket: Bucket::Held,
        });
        assert_eq!(strategy.owner_kind, OWNER_STRATEGY);
        assert_eq!(strategy.owner_user, 9);
        assert_eq!(strategy.strategy_id, 77);
    }

    #[test]
    fn discriminant_and_decimal_helpers_are_stable() {
        assert_eq!(order_side_code(OrderSide::Buy), 0);
        assert_eq!(order_side_code(OrderSide::Sell), 1);
        assert_eq!(outbox_kind_code(OutboxKind::Submit), 0);
        assert_eq!(outbox_kind_code(OutboxKind::Cancel), 1);
        assert_eq!(outbox_kind_code(OutboxKind::Amend), 2);
        assert_eq!(fixed_decimal(Fixed::from_units(-12)), "-12");
        assert_eq!(
            fixed_decimal(Fixed::from_raw(1_500_000_000_000_000_000)),
            "1.5"
        );
        assert_eq!(id_decimal(u128::MAX), u128::MAX.to_string());
        let view = account_view_from_balance(Fixed::from_units(1), Fixed::from_units(2), 3);
        assert_eq!(view.available, Fixed::from_units(1));
        assert_eq!(view.held, Fixed::from_units(2));
        assert_eq!(view.seq, 3);
    }

    #[test]
    fn entry_payload_hash_is_stable_and_sensitive() {
        let entry = ProjectionEntry {
            seq: 4,
            entry_no: 0,
            ok: true,
            command_payload: vec![1, 2, 3],
            response_payload: vec![4, 5],
            delta: ProjectionDelta::default(),
        };
        let hash = entry.payload_hash();
        assert_eq!(hash, entry.clone().payload_hash());
        let mut changed = entry.clone();
        changed.seq = 5;
        assert_ne!(hash, changed.payload_hash());
        let mut changed = entry.clone();
        changed.command_payload.push(9);
        assert_ne!(hash, changed.payload_hash());
        let mut changed = entry.clone();
        changed.ok = false;
        assert_ne!(hash, changed.payload_hash());
    }

    #[test]
    fn snapshot_folds_upserts_and_tombstones_in_key_order() {
        let key_a = AccountKey::user(1, 1, Bucket::Available);
        let key_b = AccountKey::user(2, 1, Bucket::Available);
        let mut snapshot = ProjectionSnapshot {
            seq: 1,
            accounts: vec![(key_b, Fixed::from_units(5))],
            holds: Vec::new(),
            orders: Vec::new(),
            outbox: Vec::new(),
        };
        let order = order_intent(10);
        let hold = Hold {
            id: 8,
            user: 7,
            asset: 12,
            remaining: Fixed::from_units(200),
            order_id: Some(10),
        };
        let record = OutboxRecord {
            order_id: 10,
            kind: OutboxKind::Submit,
            state: crate::types::OutboxState::Pending,
            attempts: 0,
            seq: 2,
        };
        let entry = ProjectionEntry {
            seq: 2,
            entry_no: 0,
            ok: true,
            command_payload: Vec::new(),
            response_payload: Vec::new(),
            delta: ProjectionDelta {
                accounts: vec![
                    (key_a, Some(Fixed::from_units(10))),
                    (key_b, None),
                    (key_a, Some(Fixed::ZERO)),
                ],
                holds: vec![(8, Some(hold)), (9, Some(Hold { id: 9, ..hold }))],
                orders: vec![(
                    10,
                    Some(ProjectedOrder {
                        intent: order,
                        client_order_id: Some("c".to_string()),
                    }),
                )],
                outbox: vec![((10, OutboxKind::Submit), Some(record))],
                order_history: vec![(
                    10,
                    ProjectedOrder {
                        intent: order,
                        client_order_id: Some("history".to_string()),
                    },
                )],
                fills: vec![ProjectedFill {
                    target: 1,
                    engine_id: 1,
                    log_index: 7,
                    ordinal: 2,
                    order_id: 10,
                    order_sequence: 3,
                    user: 7,
                    client_order_id: Some("history".to_string()),
                    side: OrderSide::Buy,
                    is_maker: false,
                    price: Fixed::from_units(100),
                    volume: Fixed::from_units(1),
                    notional: Fixed::from_units(100),
                    fee: Fixed::ZERO,
                    fee_asset: 12,
                    realized_pnl: Fixed::ZERO,
                    time_ms: 1_700_000_000_000,
                }],
            },
        };
        assert_eq!(entry.delta.fills[0].fill_key(), (1, 1, 7, 2));
        assert_eq!(entry.delta.fills[0].trade_id(), 7_002);
        snapshot.apply_entry(&entry);
        assert_eq!(snapshot.seq, 2);
        // The duplicate key_a tombstone/list entry applies in vector order to
        // mirror SQL statements executed in delta order.
        assert_eq!(snapshot.accounts.len(), 1);
        assert_eq!(snapshot.accounts[0].0, key_a);
        assert_eq!(snapshot.accounts[0].1, Fixed::ZERO);
        assert_eq!(snapshot.holds.len(), 2);
        assert_eq!(snapshot.orders[0].1.client_order_id.as_deref(), Some("c"));
        assert_eq!(snapshot.outbox[0].1.order_id, 10);

        // Re-applying a delete for an absent key and an upsert for an existing
        // key cover both binary-search branches.
        let delete = ProjectionEntry {
            seq: 3,
            entry_no: 0,
            ok: true,
            command_payload: Vec::new(),
            response_payload: Vec::new(),
            delta: ProjectionDelta {
                accounts: vec![(key_b, None), (key_a, Some(Fixed::from_units(3)))],
                holds: vec![(8, None), (9, None), (10, None)],
                orders: vec![(10, None), (11, None)],
                outbox: vec![
                    ((10, OutboxKind::Submit), None),
                    ((11, OutboxKind::Submit), None),
                ],
                order_history: Vec::new(),
                fills: Vec::new(),
            },
        };
        snapshot.apply_entry(&delete);
        assert_eq!(snapshot.seq, 3);
        assert_eq!(snapshot.accounts.len(), 1);
        assert_eq!(snapshot.accounts[0].1, Fixed::from_units(3));
        assert!(snapshot.holds.is_empty());
        assert!(snapshot.orders.is_empty());
        assert!(snapshot.outbox.is_empty());

        let replacement = snapshot.clone().into_replace_delta();
        assert_eq!(replacement.accounts.len(), 1);
        assert_eq!(replacement.holds.len(), 0);
        assert_eq!(replacement.orders.len(), 0);
        assert_eq!(replacement.outbox.len(), 0);
        assert!(!replacement.is_empty());
        assert!(ProjectionDelta::default().is_empty());
    }

    #[test]
    fn delta_sort_and_feed_up_to_date() {
        let mut delta = ProjectionDelta {
            accounts: vec![
                (AccountKey::user(2, 1, Bucket::Available), None),
                (AccountKey::user(1, 1, Bucket::Available), None),
            ],
            holds: vec![(2, None), (1, None)],
            orders: vec![(20, None), (10, None)],
            outbox: vec![
                ((2, OutboxKind::Cancel), None),
                ((1, OutboxKind::Submit), None),
            ],
            order_history: Vec::new(),
            fills: Vec::new(),
        };
        delta.sort();
        assert_eq!(
            delta.accounts[0].0,
            AccountKey::user(1, 1, Bucket::Available)
        );
        assert_eq!(delta.holds[0].0, 1);
        assert_eq!(delta.orders[0].0, 10);
        assert_eq!(delta.outbox[0].0, (1, OutboxKind::Submit));

        let page = ProjectionFeedPage {
            after_seq: 5,
            head_seq: 5,
            floor_seq: 0,
            entries: Vec::new(),
            snapshot: None,
        };
        assert!(page.is_up_to_date());
        let pending = ProjectionFeedPage {
            entries: vec![ProjectionEntry {
                seq: 6,
                entry_no: 0,
                ok: true,
                command_payload: Vec::new(),
                response_payload: Vec::new(),
                delta: ProjectionDelta::default(),
            }],
            ..page.clone()
        };
        assert!(!pending.is_up_to_date());
    }
}
