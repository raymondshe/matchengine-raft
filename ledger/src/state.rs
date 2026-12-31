//! Deterministic in-memory ledger state.
//!
//! The state is a double-entry chart of accounts: every deposit, withdrawal,
//! reserve, release, transfer and order intent posts equal and opposite
//! deltas, so each asset's accounts sum to zero. User available/held buckets
//! may never go negative. The ledger's Raft log is the durable source of this
//! state.
//!
//! Hot apply uses `FxHashMap`; snapshots and the state hash use a canonical,
//! sorted representation so every replica produces the same bytes/hash.

use std::collections::BTreeMap;

use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;
use serde::Deserialize;
use serde::Serialize;

use crate::grid::GridPolicy;
use crate::grid::GridPolicyV12;
use crate::grid::GridStrategyRecord;
use crate::grid::GridStrategyRecordV12;
use crate::grid::GridTransferRecord;
use crate::projection::ProjectedFill;
use crate::projection::ProjectedOrder;
use crate::projection::ProjectionDelta;
use crate::projection::ProjectionEntry;
use crate::projection::ProjectionSnapshot;
use crate::types::AccountView;
use crate::types::AssetId;
use crate::types::ClientKey;
use crate::types::EngineEvent;
use crate::types::EngineEventKind;
use crate::types::ExternalRef;
use crate::types::FeeLeg;
use crate::types::FillInstruction;
use crate::types::FillKey;
use crate::types::HoldId;
use crate::types::LedgerCommand;
use crate::types::LedgerErrorCode;
use crate::types::LedgerOutcome;
use crate::types::LedgerResponse;
use crate::types::OrderId;
use crate::types::OrderIntent;
use crate::types::OrderSide;
use crate::types::OrderState;
use crate::types::OrderView;
use crate::types::OutboxKind;
use crate::types::OutboxRecord;
use crate::types::OutboxState;
use crate::types::PendingAmend;
use crate::types::PostingRole;
use crate::types::ReconcileOrder;
use crate::types::SettlementId;
use crate::types::SpotPosting;
use crate::types::TargetId;
use crate::types::TargetStatus;
use crate::types::UserId;

/// Grid command handlers implemented as a child module so they share private
/// access to `LedgerState` without widening the crate's public surface.
mod grid;

/// Who owns an account.
///
/// The ledger is double-entry: every asset's rows sum to zero. `External` is
/// the contra boundary for money entering or leaving the ledger. A deposit
/// posts `-amount` here and `+amount` to the user, so a negative external
/// balance is the normal offset to user deposits; a withdrawal reverses it.
/// `Fee` accumulates maker/taker fees, and `Suspense` is reserved for manual
/// reconciliation (currently unused). None of the internal owners is a
/// tradable user account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum AccountOwner {
    User(UserId),
    External,
    Suspense,
    Fee,
    /// Per-asset contra account for cross-shard fills. Each shard posts its
    /// local user's leg against Clearing; the two sides net to zero across the
    /// family. Appended after the legacy owners so old snapshots decode.
    Clearing,
    /// Isolated grid strategy sub-account inside the owner's product cell.
    /// Appended after Clearing so legacy postcard snapshots decode unchanged.
    Strategy {
        user: UserId,
        strategy_id: u64,
    },
}

/// The two user buckets. Internal accounts use `Available`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Bucket {
    Available,
    Held,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AccountKey {
    pub owner: AccountOwner,
    pub asset: AssetId,
    pub bucket: Bucket,
}

impl AccountKey {
    pub const fn user(user: UserId, asset: AssetId, bucket: Bucket) -> Self {
        Self {
            owner: AccountOwner::User(user),
            asset,
            bucket,
        }
    }

    /// The per-asset outside-world boundary used by deposits and withdrawals.
    /// Its balance is normally negative by the total of outstanding user
    /// deposits; every asset still sums to zero across all owners.
    pub const fn external(asset: AssetId) -> Self {
        Self {
            owner: AccountOwner::External,
            asset,
            bucket: Bucket::Available,
        }
    }

    /// Per-asset clearing account used by cross-shard fill postings.
    pub const fn clearing(asset: AssetId) -> Self {
        Self {
            owner: AccountOwner::Clearing,
            asset,
            bucket: Bucket::Available,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    pub id: HoldId,
    pub user: UserId,
    pub asset: AssetId,
    pub remaining: Fixed,
    /// Present for an order hold; `None` for a withdrawal/administrative hold.
    pub order_id: Option<OrderId>,
}

/// Canonical snapshot/hash representation. `Vec` order is sorted by key so it
/// is independent of the hash map's iteration order.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalState {
    pub accounts: Vec<(AccountKey, Fixed)>,
    pub holds: Vec<(HoldId, Hold)>,
    pub orders: Vec<(OrderId, OrderIntent)>,
    pub outbox: Vec<((OrderId, OutboxKind), OutboxRecord)>,
    pub outbox_leases: Vec<((OrderId, OutboxKind), OutboxLease)>,
    pub seen_external: Vec<(u8, ExternalRef)>,
    pub seen_fills: Vec<(FillKey, u64)>,
    pub sequence_orders: Vec<((TargetId, u64), OrderId)>,
    pub engine_cursors: Vec<((TargetId, u64), EventId)>,
    pub seen_settlements: Vec<(SettlementId, u64)>,
    pub target_status: Vec<(TargetId, TargetStatus)>,
    pub seq: u64,
    /// Highest `updated_seq` of a terminal order removed by the retention cap.
    /// A v6 snapshot loads with 0 because it had no pruning.
    pub terminal_watermark: u64,
    /// Durable `order_id -> clientOrderId` mapping (snapshot v8). A v7
    /// snapshot loads with an empty mapping.
    pub client_order_ids: Vec<(OrderId, String)>,
    /// Grid state added in snapshot v10. Older snapshots load with empty grid state.
    pub grid_strategies: Vec<(u64, GridStrategyRecord)>,
    pub grid_by_client: Vec<(String, u64)>,
    pub grid_transfers: Vec<GridTransferRecord>,
    pub grid_policy: GridPolicy,
    pub strategy_holds: Vec<(HoldId, u64)>,
    pub outbox_traffic_class: Vec<((OrderId, OutboxKind), u8)>,
    pub next_strategy_id: u64,
    /// Engine symbol id per grid strategy (snapshot v11). Older snapshots load
    /// with an empty map; legacy grid children then default to symbol id 1.
    pub grid_symbol_ids: Vec<(u64, u32)>,
    /// Durable grid-transfer idempotency receipts (snapshot v14), keyed by
    /// `(strategy_id, client_transfer_id_hash)` and carrying the accepted
    /// revision. Audit rows may be pruned; these receipts may not.
    pub grid_transfer_receipts: Vec<((u64, u64), u64)>,
}

/// Canonical state at snapshot v12, before #69b/#69c added the fill
/// lifecycle fields and admission policy. Only the snapshot decoder uses this
/// shape because postcard is positional.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CanonicalStateV12 {
    accounts: Vec<(AccountKey, Fixed)>,
    holds: Vec<(HoldId, Hold)>,
    orders: Vec<(OrderId, OrderIntent)>,
    outbox: Vec<((OrderId, OutboxKind), OutboxRecord)>,
    outbox_leases: Vec<((OrderId, OutboxKind), OutboxLease)>,
    seen_external: Vec<(u8, ExternalRef)>,
    seen_fills: Vec<(FillKey, u64)>,
    sequence_orders: Vec<((TargetId, u64), OrderId)>,
    engine_cursors: Vec<((TargetId, u64), EventId)>,
    seen_settlements: Vec<(SettlementId, u64)>,
    target_status: Vec<(TargetId, TargetStatus)>,
    seq: u64,
    terminal_watermark: u64,
    client_order_ids: Vec<(OrderId, String)>,
    grid_strategies: Vec<(u64, GridStrategyRecordV12)>,
    grid_by_client: Vec<(String, u64)>,
    grid_transfers: Vec<GridTransferRecord>,
    grid_policy: GridPolicyV12,
    strategy_holds: Vec<(HoldId, u64)>,
    outbox_traffic_class: Vec<((OrderId, OutboxKind), u8)>,
    next_strategy_id: u64,
    grid_symbol_ids: Vec<(u64, u32)>,
}

/// Canonical state at snapshot v13, before durable grid-transfer idempotency
/// receipts were separated from the bounded audit ring. The v14 decoder adds
/// an empty receipt map.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CanonicalStateV13 {
    accounts: Vec<(AccountKey, Fixed)>,
    holds: Vec<(HoldId, Hold)>,
    orders: Vec<(OrderId, OrderIntent)>,
    outbox: Vec<((OrderId, OutboxKind), OutboxRecord)>,
    outbox_leases: Vec<((OrderId, OutboxKind), OutboxLease)>,
    seen_external: Vec<(u8, ExternalRef)>,
    seen_fills: Vec<(FillKey, u64)>,
    sequence_orders: Vec<((TargetId, u64), OrderId)>,
    engine_cursors: Vec<((TargetId, u64), EventId)>,
    seen_settlements: Vec<(SettlementId, u64)>,
    target_status: Vec<(TargetId, TargetStatus)>,
    seq: u64,
    terminal_watermark: u64,
    client_order_ids: Vec<(OrderId, String)>,
    grid_strategies: Vec<(u64, GridStrategyRecord)>,
    grid_by_client: Vec<(String, u64)>,
    grid_transfers: Vec<GridTransferRecord>,
    grid_policy: GridPolicy,
    strategy_holds: Vec<(HoldId, u64)>,
    outbox_traffic_class: Vec<((OrderId, OutboxKind), u8)>,
    next_strategy_id: u64,
    grid_symbol_ids: Vec<(u64, u32)>,
}

impl From<CanonicalStateV13> for CanonicalState {
    fn from(state: CanonicalStateV13) -> Self {
        Self {
            accounts: state.accounts,
            holds: state.holds,
            orders: state.orders,
            outbox: state.outbox,
            outbox_leases: state.outbox_leases,
            seen_external: state.seen_external,
            seen_fills: state.seen_fills,
            sequence_orders: state.sequence_orders,
            engine_cursors: state.engine_cursors,
            seen_settlements: state.seen_settlements,
            target_status: state.target_status,
            seq: state.seq,
            terminal_watermark: state.terminal_watermark,
            client_order_ids: state.client_order_ids,
            grid_strategies: state.grid_strategies,
            grid_by_client: state.grid_by_client,
            grid_transfers: state.grid_transfers,
            grid_policy: state.grid_policy,
            strategy_holds: state.strategy_holds,
            outbox_traffic_class: state.outbox_traffic_class,
            next_strategy_id: state.next_strategy_id,
            grid_symbol_ids: state.grid_symbol_ids,
            grid_transfer_receipts: Vec::new(),
        }
    }
}

impl From<CanonicalState> for CanonicalStateV13 {
    fn from(state: CanonicalState) -> Self {
        Self {
            accounts: state.accounts,
            holds: state.holds,
            orders: state.orders,
            outbox: state.outbox,
            outbox_leases: state.outbox_leases,
            seen_external: state.seen_external,
            seen_fills: state.seen_fills,
            sequence_orders: state.sequence_orders,
            engine_cursors: state.engine_cursors,
            seen_settlements: state.seen_settlements,
            target_status: state.target_status,
            seq: state.seq,
            terminal_watermark: state.terminal_watermark,
            client_order_ids: state.client_order_ids,
            grid_strategies: state.grid_strategies,
            grid_by_client: state.grid_by_client,
            grid_transfers: state.grid_transfers,
            grid_policy: state.grid_policy,
            strategy_holds: state.strategy_holds,
            outbox_traffic_class: state.outbox_traffic_class,
            next_strategy_id: state.next_strategy_id,
            grid_symbol_ids: state.grid_symbol_ids,
        }
    }
}

impl From<CanonicalStateV12> for CanonicalState {
    fn from(state: CanonicalStateV12) -> Self {
        Self {
            accounts: state.accounts,
            holds: state.holds,
            orders: state.orders,
            outbox: state.outbox,
            outbox_leases: state.outbox_leases,
            seen_external: state.seen_external,
            seen_fills: state.seen_fills,
            sequence_orders: state.sequence_orders,
            engine_cursors: state.engine_cursors,
            seen_settlements: state.seen_settlements,
            target_status: state.target_status,
            seq: state.seq,
            terminal_watermark: state.terminal_watermark,
            client_order_ids: state.client_order_ids,
            grid_strategies: state
                .grid_strategies
                .into_iter()
                .map(|(id, record)| (id, record.into()))
                .collect(),
            grid_by_client: state.grid_by_client,
            grid_transfers: state.grid_transfers,
            grid_policy: state.grid_policy.into(),
            strategy_holds: state.strategy_holds,
            outbox_traffic_class: state.outbox_traffic_class,
            next_strategy_id: state.next_strategy_id,
            grid_symbol_ids: state.grid_symbol_ids,
            grid_transfer_receipts: Vec::new(),
        }
    }
}

/// Legacy fill dedupe key from snapshots v4-v11:
/// `(engine_id, log_index, ordinal)`. It omitted the target id, so a v11
/// snapshot cannot be mapped safely to the target-scoped v12 key and its
/// unscoped dedupe entries are dropped on load (the replicated engine
/// cursors still prevent normal stream replay).
pub(crate) type LegacyFillKey = (u64, u64, u32);

/// Canonical state at snapshot v11, before the fill key gained the target id.
/// Only the snapshot decoder uses this shape because postcard is positional
/// and has no field defaults.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CanonicalStateV11 {
    accounts: Vec<(AccountKey, Fixed)>,
    holds: Vec<(HoldId, Hold)>,
    orders: Vec<(OrderId, OrderIntent)>,
    outbox: Vec<((OrderId, OutboxKind), OutboxRecord)>,
    outbox_leases: Vec<((OrderId, OutboxKind), OutboxLease)>,
    seen_external: Vec<(u8, ExternalRef)>,
    seen_fills: Vec<(LegacyFillKey, u64)>,
    sequence_orders: Vec<((TargetId, u64), OrderId)>,
    engine_cursors: Vec<((TargetId, u64), EventId)>,
    seen_settlements: Vec<(SettlementId, u64)>,
    target_status: Vec<(TargetId, TargetStatus)>,
    seq: u64,
    terminal_watermark: u64,
    client_order_ids: Vec<(OrderId, String)>,
    grid_strategies: Vec<(u64, GridStrategyRecordV12)>,
    grid_by_client: Vec<(String, u64)>,
    grid_transfers: Vec<GridTransferRecord>,
    grid_policy: GridPolicyV12,
    strategy_holds: Vec<(HoldId, u64)>,
    outbox_traffic_class: Vec<((OrderId, OutboxKind), u8)>,
    next_strategy_id: u64,
    grid_symbol_ids: Vec<(u64, u32)>,
}

impl From<CanonicalStateV11> for CanonicalState {
    fn from(state: CanonicalStateV11) -> Self {
        Self {
            accounts: state.accounts,
            holds: state.holds,
            orders: state.orders,
            outbox: state.outbox,
            outbox_leases: state.outbox_leases,
            seen_external: state.seen_external,
            seen_fills: Vec::new(),
            sequence_orders: state.sequence_orders,
            engine_cursors: state.engine_cursors,
            seen_settlements: state.seen_settlements,
            target_status: state.target_status,
            seq: state.seq,
            terminal_watermark: state.terminal_watermark,
            client_order_ids: state.client_order_ids,
            grid_strategies: state
                .grid_strategies
                .into_iter()
                .map(|(id, record)| (id, record.into()))
                .collect(),
            grid_by_client: state.grid_by_client,
            grid_transfers: state.grid_transfers,
            grid_policy: state.grid_policy.into(),
            strategy_holds: state.strategy_holds,
            outbox_traffic_class: state.outbox_traffic_class,
            next_strategy_id: state.next_strategy_id,
            grid_symbol_ids: state.grid_symbol_ids,
            grid_transfer_receipts: Vec::new(),
        }
    }
}

/// Canonical state before grid symbol ids (snapshot v10). Only the snapshot
/// decoder uses this shape because postcard is positional and has no field
/// defaults.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CanonicalStateV10 {
    accounts: Vec<(AccountKey, Fixed)>,
    holds: Vec<(HoldId, Hold)>,
    orders: Vec<(OrderId, OrderIntent)>,
    outbox: Vec<((OrderId, OutboxKind), OutboxRecord)>,
    outbox_leases: Vec<((OrderId, OutboxKind), OutboxLease)>,
    seen_external: Vec<(u8, ExternalRef)>,
    seen_fills: Vec<(LegacyFillKey, u64)>,
    sequence_orders: Vec<((TargetId, u64), OrderId)>,
    engine_cursors: Vec<((TargetId, u64), EventId)>,
    seen_settlements: Vec<(SettlementId, u64)>,
    target_status: Vec<(TargetId, TargetStatus)>,
    seq: u64,
    terminal_watermark: u64,
    client_order_ids: Vec<(OrderId, String)>,
    grid_strategies: Vec<(u64, GridStrategyRecordV12)>,
    grid_by_client: Vec<(String, u64)>,
    grid_transfers: Vec<GridTransferRecord>,
    grid_policy: GridPolicyV12,
    strategy_holds: Vec<(HoldId, u64)>,
    outbox_traffic_class: Vec<((OrderId, OutboxKind), u8)>,
    next_strategy_id: u64,
}

impl From<CanonicalStateV10> for CanonicalState {
    fn from(state: CanonicalStateV10) -> Self {
        Self {
            accounts: state.accounts,
            holds: state.holds,
            orders: state.orders,
            outbox: state.outbox,
            outbox_leases: state.outbox_leases,
            seen_external: state.seen_external,
            seen_fills: Vec::new(),
            sequence_orders: state.sequence_orders,
            engine_cursors: state.engine_cursors,
            seen_settlements: state.seen_settlements,
            target_status: state.target_status,
            seq: state.seq,
            terminal_watermark: state.terminal_watermark,
            client_order_ids: state.client_order_ids,
            grid_strategies: state
                .grid_strategies
                .into_iter()
                .map(|(id, record)| (id, record.into()))
                .collect(),
            grid_by_client: state.grid_by_client,
            grid_transfers: state.grid_transfers,
            grid_policy: state.grid_policy.into(),
            strategy_holds: state.strategy_holds,
            outbox_traffic_class: state.outbox_traffic_class,
            next_strategy_id: state.next_strategy_id,
            grid_symbol_ids: Vec::new(),
            grid_transfer_receipts: Vec::new(),
        }
    }
}

/// Canonical state before grid state (snapshot v9). Only the snapshot decoder
/// uses this shape because postcard is positional and has no field defaults.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CanonicalStateV9 {
    accounts: Vec<(AccountKey, Fixed)>,
    holds: Vec<(HoldId, Hold)>,
    orders: Vec<(OrderId, OrderIntent)>,
    outbox: Vec<((OrderId, OutboxKind), OutboxRecord)>,
    outbox_leases: Vec<((OrderId, OutboxKind), OutboxLease)>,
    seen_external: Vec<(u8, ExternalRef)>,
    seen_fills: Vec<(LegacyFillKey, u64)>,
    sequence_orders: Vec<((TargetId, u64), OrderId)>,
    engine_cursors: Vec<((TargetId, u64), EventId)>,
    seen_settlements: Vec<(SettlementId, u64)>,
    target_status: Vec<(TargetId, TargetStatus)>,
    seq: u64,
    terminal_watermark: u64,
    client_order_ids: Vec<(OrderId, String)>,
}

impl From<CanonicalStateV9> for CanonicalState {
    fn from(state: CanonicalStateV9) -> Self {
        Self {
            accounts: state.accounts,
            holds: state.holds,
            orders: state.orders,
            outbox: state.outbox,
            outbox_leases: state.outbox_leases,
            seen_external: state.seen_external,
            seen_fills: Vec::new(),
            sequence_orders: state.sequence_orders,
            engine_cursors: state.engine_cursors,
            seen_settlements: state.seen_settlements,
            target_status: state.target_status,
            seq: state.seq,
            terminal_watermark: state.terminal_watermark,
            client_order_ids: state.client_order_ids,
            grid_strategies: Vec::new(),
            grid_by_client: Vec::new(),
            grid_transfers: Vec::new(),
            grid_policy: GridPolicy::default(),
            strategy_holds: Vec::new(),
            outbox_traffic_class: Vec::new(),
            next_strategy_id: 1,
            grid_symbol_ids: Vec::new(),
            grid_transfer_receipts: Vec::new(),
        }
    }
}

/// Canonical state before the v8 client-order-id mapping. Only the snapshot
/// decoder uses it: postcard is not self-describing, so a v7 body cannot be
/// decoded into the extended `CanonicalState` without this shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CanonicalStateV7 {
    accounts: Vec<(AccountKey, Fixed)>,
    holds: Vec<(HoldId, Hold)>,
    orders: Vec<(OrderId, OrderIntent)>,
    outbox: Vec<((OrderId, OutboxKind), OutboxRecord)>,
    outbox_leases: Vec<((OrderId, OutboxKind), OutboxLease)>,
    seen_external: Vec<(u8, ExternalRef)>,
    seen_fills: Vec<(LegacyFillKey, u64)>,
    sequence_orders: Vec<((TargetId, u64), OrderId)>,
    engine_cursors: Vec<((TargetId, u64), EventId)>,
    seen_settlements: Vec<(SettlementId, u64)>,
    target_status: Vec<(TargetId, TargetStatus)>,
    seq: u64,
    terminal_watermark: u64,
}

impl From<CanonicalStateV7> for CanonicalState {
    fn from(state: CanonicalStateV7) -> Self {
        Self {
            accounts: state.accounts,
            holds: state.holds,
            orders: state.orders,
            outbox: state.outbox,
            outbox_leases: state.outbox_leases,
            seen_external: state.seen_external,
            seen_fills: Vec::new(),
            sequence_orders: state.sequence_orders,
            engine_cursors: state.engine_cursors,
            seen_settlements: state.seen_settlements,
            target_status: state.target_status,
            seq: state.seq,
            terminal_watermark: state.terminal_watermark,
            client_order_ids: Vec::new(),
            grid_strategies: Vec::new(),
            grid_by_client: Vec::new(),
            grid_transfers: Vec::new(),
            grid_policy: GridPolicy::default(),
            strategy_holds: Vec::new(),
            outbox_traffic_class: Vec::new(),
            next_strategy_id: 1,
            grid_symbol_ids: Vec::new(),
            grid_transfer_receipts: Vec::new(),
        }
    }
}

/// Canonical state before the v6 replicated outbox leases. Only the snapshot
/// decoder uses it: postcard is not self-describing, so a v5 body cannot be
/// decoded into the extended `CanonicalState` without this explicit shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CanonicalStateV5 {
    accounts: Vec<(AccountKey, Fixed)>,
    holds: Vec<(HoldId, Hold)>,
    orders: Vec<(OrderId, OrderIntent)>,
    outbox: Vec<((OrderId, OutboxKind), OutboxRecord)>,
    seen_external: Vec<(u8, ExternalRef)>,
    seen_fills: Vec<(LegacyFillKey, u64)>,
    sequence_orders: Vec<((TargetId, u64), OrderId)>,
    engine_cursors: Vec<((TargetId, u64), EventId)>,
    seen_settlements: Vec<(SettlementId, u64)>,
    target_status: Vec<(TargetId, TargetStatus)>,
    seq: u64,
}

/// Canonical state before the v5 target-status gate. Only the snapshot
/// decoder uses it: postcard is not self-describing, so a v4 body cannot be
/// decoded into the extended `CanonicalState` without this explicit shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CanonicalStateV4 {
    accounts: Vec<(AccountKey, Fixed)>,
    holds: Vec<(HoldId, Hold)>,
    orders: Vec<(OrderId, OrderIntent)>,
    outbox: Vec<((OrderId, OutboxKind), OutboxRecord)>,
    seen_external: Vec<(u8, ExternalRef)>,
    seen_fills: Vec<(LegacyFillKey, u64)>,
    sequence_orders: Vec<((TargetId, u64), OrderId)>,
    engine_cursors: Vec<((TargetId, u64), EventId)>,
    seen_settlements: Vec<(SettlementId, u64)>,
    seq: u64,
}

impl From<CanonicalStateV4> for CanonicalState {
    fn from(state: CanonicalStateV4) -> Self {
        Self {
            accounts: state.accounts,
            holds: state.holds,
            orders: state.orders,
            outbox: state.outbox,
            outbox_leases: Vec::new(),
            seen_external: state.seen_external,
            seen_fills: Vec::new(),
            sequence_orders: state.sequence_orders,
            engine_cursors: state.engine_cursors,
            seen_settlements: state.seen_settlements,
            target_status: Vec::new(),
            seq: state.seq,
            terminal_watermark: 0,
            client_order_ids: Vec::new(),
            grid_strategies: Vec::new(),
            grid_by_client: Vec::new(),
            grid_transfers: Vec::new(),
            grid_policy: GridPolicy::default(),
            strategy_holds: Vec::new(),
            outbox_traffic_class: Vec::new(),
            next_strategy_id: 1,
            grid_symbol_ids: Vec::new(),
            grid_transfer_receipts: Vec::new(),
        }
    }
}

impl From<CanonicalStateV5> for CanonicalState {
    fn from(state: CanonicalStateV5) -> Self {
        Self {
            accounts: state.accounts,
            holds: state.holds,
            orders: state.orders,
            outbox: state.outbox,
            outbox_leases: Vec::new(),
            seen_external: state.seen_external,
            seen_fills: Vec::new(),
            sequence_orders: state.sequence_orders,
            engine_cursors: state.engine_cursors,
            seen_settlements: state.seen_settlements,
            target_status: state.target_status,
            seq: state.seq,
            terminal_watermark: 0,
            client_order_ids: Vec::new(),
            grid_strategies: Vec::new(),
            grid_by_client: Vec::new(),
            grid_transfers: Vec::new(),
            grid_policy: GridPolicy::default(),
            strategy_holds: Vec::new(),
            outbox_traffic_class: Vec::new(),
            next_strategy_id: 1,
            grid_symbol_ids: Vec::new(),
            grid_transfer_receipts: Vec::new(),
        }
    }
}

/// Canonical state before the v7 terminal-order retention watermark. Only the
/// snapshot decoder uses it: postcard is not self-describing, so a v6 body
/// cannot be decoded into the extended `CanonicalState` without this shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CanonicalStateV6 {
    accounts: Vec<(AccountKey, Fixed)>,
    holds: Vec<(HoldId, Hold)>,
    orders: Vec<(OrderId, OrderIntent)>,
    outbox: Vec<((OrderId, OutboxKind), OutboxRecord)>,
    outbox_leases: Vec<((OrderId, OutboxKind), OutboxLease)>,
    seen_external: Vec<(u8, ExternalRef)>,
    seen_fills: Vec<(LegacyFillKey, u64)>,
    sequence_orders: Vec<((TargetId, u64), OrderId)>,
    engine_cursors: Vec<((TargetId, u64), EventId)>,
    seen_settlements: Vec<(SettlementId, u64)>,
    target_status: Vec<(TargetId, TargetStatus)>,
    seq: u64,
}

impl From<CanonicalStateV6> for CanonicalState {
    fn from(state: CanonicalStateV6) -> Self {
        Self {
            accounts: state.accounts,
            holds: state.holds,
            orders: state.orders,
            outbox: state.outbox,
            outbox_leases: state.outbox_leases,
            seen_external: state.seen_external,
            seen_fills: Vec::new(),
            sequence_orders: state.sequence_orders,
            engine_cursors: state.engine_cursors,
            seen_settlements: state.seen_settlements,
            target_status: state.target_status,
            seq: state.seq,
            terminal_watermark: 0,
            client_order_ids: Vec::new(),
            grid_strategies: Vec::new(),
            grid_by_client: Vec::new(),
            grid_transfers: Vec::new(),
            grid_policy: GridPolicy::default(),
            strategy_holds: Vec::new(),
            outbox_traffic_class: Vec::new(),
            next_strategy_id: 1,
            grid_symbol_ids: Vec::new(),
            grid_transfer_receipts: Vec::new(),
        }
    }
}

#[cfg(test)]
impl From<CanonicalState> for CanonicalStateV11 {
    fn from(state: CanonicalState) -> Self {
        Self {
            accounts: state.accounts,
            holds: state.holds,
            orders: state.orders,
            outbox: state.outbox,
            outbox_leases: state.outbox_leases,
            seen_external: state.seen_external,
            seen_fills: state
                .seen_fills
                .into_iter()
                .map(|((_target, engine_id, log_index, ordinal), hash)| {
                    ((engine_id, log_index, ordinal), hash)
                })
                .collect(),
            sequence_orders: state.sequence_orders,
            engine_cursors: state.engine_cursors,
            seen_settlements: state.seen_settlements,
            target_status: state.target_status,
            seq: state.seq,
            terminal_watermark: state.terminal_watermark,
            client_order_ids: state.client_order_ids,
            grid_strategies: state
                .grid_strategies
                .into_iter()
                .map(|(id, record)| (id, record.into()))
                .collect(),
            grid_by_client: state.grid_by_client,
            grid_transfers: state.grid_transfers,
            grid_policy: state.grid_policy.into(),
            strategy_holds: state.strategy_holds,
            outbox_traffic_class: state.outbox_traffic_class,
            next_strategy_id: state.next_strategy_id,
            grid_symbol_ids: state.grid_symbol_ids,
        }
    }
}

#[cfg(test)]
impl From<CanonicalState> for CanonicalStateV12 {
    fn from(state: CanonicalState) -> Self {
        Self {
            accounts: state.accounts,
            holds: state.holds,
            orders: state.orders,
            outbox: state.outbox,
            outbox_leases: state.outbox_leases,
            seen_external: state.seen_external,
            seen_fills: state.seen_fills,
            sequence_orders: state.sequence_orders,
            engine_cursors: state.engine_cursors,
            seen_settlements: state.seen_settlements,
            target_status: state.target_status,
            seq: state.seq,
            terminal_watermark: state.terminal_watermark,
            client_order_ids: state.client_order_ids,
            grid_strategies: state
                .grid_strategies
                .into_iter()
                .map(|(id, record)| (id, record.into()))
                .collect(),
            grid_by_client: state.grid_by_client,
            grid_transfers: state.grid_transfers,
            grid_policy: state.grid_policy.into(),
            strategy_holds: state.strategy_holds,
            outbox_traffic_class: state.outbox_traffic_class,
            next_strategy_id: state.next_strategy_id,
            grid_symbol_ids: state.grid_symbol_ids,
        }
    }
}

#[cfg(test)]
impl From<CanonicalState> for CanonicalStateV7 {
    fn from(state: CanonicalState) -> Self {
        Self {
            accounts: state.accounts,
            holds: state.holds,
            orders: state.orders,
            outbox: state.outbox,
            outbox_leases: state.outbox_leases,
            seen_external: state.seen_external,
            seen_fills: Vec::new(),
            sequence_orders: state.sequence_orders,
            engine_cursors: state.engine_cursors,
            seen_settlements: state.seen_settlements,
            target_status: state.target_status,
            seq: state.seq,
            terminal_watermark: state.terminal_watermark,
        }
    }
}

#[cfg(test)]
impl From<CanonicalState> for CanonicalStateV6 {
    fn from(state: CanonicalState) -> Self {
        Self {
            accounts: state.accounts,
            holds: state.holds,
            orders: state.orders,
            outbox: state.outbox,
            outbox_leases: state.outbox_leases,
            seen_external: state.seen_external,
            seen_fills: Vec::new(),
            sequence_orders: state.sequence_orders,
            engine_cursors: state.engine_cursors,
            seen_settlements: state.seen_settlements,
            target_status: state.target_status,
            seq: state.seq,
        }
    }
}

#[cfg(test)]
impl From<CanonicalState> for CanonicalStateV4 {
    fn from(state: CanonicalState) -> Self {
        Self {
            accounts: state.accounts,
            holds: state.holds,
            orders: state.orders,
            outbox: state.outbox,
            seen_external: state.seen_external,
            seen_fills: Vec::new(),
            sequence_orders: state.sequence_orders,
            engine_cursors: state.engine_cursors,
            seen_settlements: state.seen_settlements,
            seq: state.seq,
        }
    }
}

#[cfg(test)]
impl From<CanonicalState> for CanonicalStateV5 {
    fn from(state: CanonicalState) -> Self {
        Self {
            accounts: state.accounts,
            holds: state.holds,
            orders: state.orders,
            outbox: state.outbox,
            seen_external: state.seen_external,
            seen_fills: Vec::new(),
            sequence_orders: state.sequence_orders,
            engine_cursors: state.engine_cursors,
            seen_settlements: state.seen_settlements,
            target_status: state.target_status,
            seq: state.seq,
        }
    }
}

/// All replicated ledger state.
#[derive(Debug, Clone, Default)]
pub struct LedgerState {
    accounts: FxHashMap<AccountKey, Fixed>,
    holds: FxHashMap<HoldId, Hold>,
    orders: FxHashMap<OrderId, OrderIntent>,
    client_orders: FxHashMap<(UserId, TargetId, ClientKey), OrderId>,
    /// Durable `order_id -> original clientOrderId` mapping (snapshot v8).
    client_order_ids: FxHashMap<OrderId, String>,
    outbox: FxHashMap<(OrderId, OutboxKind), OutboxRecord>,
    /// Replicated dispatcher leases. They are persisted in snapshot v6 so a
    /// leader change cannot duplicate a claimed record until the lease expires.
    outbox_leases: FxHashMap<(OrderId, OutboxKind), OutboxLease>,
    seen_external: FxHashSet<(u8, ExternalRef)>,
    /// `event -> payload hash` for fill idempotency.
    seen_fills: FxHashMap<FillKey, u64>,
    /// `(target, engine_sequence) -> order id` for engine-event ingestion.
    sequence_orders: FxHashMap<(TargetId, u64), OrderId>,
    /// `(target, engine_id) -> last applied engine event`.
    engine_cursors: FxHashMap<(TargetId, u64), EventId>,
    /// `settlement_id -> payload hash` for atomic batches.
    seen_settlements: FxHashMap<SettlementId, u64>,
    /// Replicated close-only gate per engine target. Absent means open.
    target_status: BTreeMap<TargetId, TargetStatus>,
    /// Runtime index of retained terminal orders, oldest first. Rebuilt on
    /// load; not part of the snapshot because it is derivable from `orders`.
    terminal_orders: std::collections::BTreeSet<(u64, OrderId)>,
    /// Highest terminal `updated_seq` pruned by the cap. Persisted in v7.
    terminal_watermark: u64,
    seq: u64,
    /// Active batch undo log. Only `SettleBatch`/`ApplyEngineEvents` set it;
    /// touched entries are copied here instead of cloning the whole state.
    journal: Option<BatchJournal>,
    /// Replicated grid strategies keyed by ledger-allocated `strategy_id`.
    grid_strategies: std::collections::BTreeMap<u64, GridStrategyRecord>,
    /// Idempotency index for `client_strategy_id`.
    grid_by_client: FxHashMap<String, u64>,
    /// Owner -> strategy ids, bounded by replicated policy.
    grid_by_user: FxHashMap<UserId, Vec<u64>>,
    /// Audit log of parent↔strategy transfers.
    grid_transfers: Vec<GridTransferRecord>,
    /// Durable transfer idempotency receipts, independent of audit retention.
    grid_transfer_receipts: FxHashMap<(u64, u64), u64>,
    /// Replicated operator policy and kill switch.
    grid_policy: GridPolicy,
    /// `hold_id -> strategy_id` for holds owned by strategy sub-accounts.
    strategy_holds: FxHashMap<HoldId, u64>,
    /// `(order_id, outbox_kind) -> traffic class` for priority dispatch.
    outbox_traffic_class: FxHashMap<(OrderId, OutboxKind), u8>,
    /// Monotonic strategy id allocator.
    next_strategy_id: u64,
    /// Engine symbol id for each strategy's child orders.
    grid_symbol_ids: FxHashMap<u64, u32>,
    /// Whether `apply` should record projection deltas for the PostgreSQL
    /// projector. Disabled for direct unit/bench tests that do not need it.
    projection_enabled: bool,
    /// Keys touched by the current command while projection capture is active.
    projection_touched: Option<ProjectionTouched>,
    /// Projection entries produced by the most recent `apply` call(s), drained
    /// by the state machine after the Raft entry is applied.
    pending_projection: Vec<ProjectionEntry>,
}

/// Keys whose final state is captured into one `ProjectionDelta`.
#[derive(Debug, Clone, Default)]
struct ProjectionTouched {
    accounts: FxHashSet<AccountKey>,
    holds: FxHashSet<HoldId>,
    orders: FxHashSet<OrderId>,
    outbox: FxHashSet<(OrderId, OutboxKind)>,
    /// Last projected order row captured at retention deletion. The live
    /// order map no longer has it when the delta is finalized.
    removed_orders: FxHashMap<OrderId, ProjectedOrder>,
    /// Fill legs applied by the current command.
    fills: Vec<ProjectedFill>,
}

impl ProjectionTouched {
    fn from_delta(delta: &ProjectionDelta) -> Self {
        Self {
            accounts: delta.accounts.iter().map(|(key, _)| *key).collect(),
            holds: delta.holds.iter().map(|(key, _)| *key).collect(),
            orders: delta
                .orders
                .iter()
                .map(|(key, _)| *key)
                .chain(delta.order_history.iter().map(|(key, _)| *key))
                .collect(),
            outbox: delta.outbox.iter().map(|(key, _)| *key).collect(),
            removed_orders: FxHashMap::default(),
            // A rolled-back placement batch never settles fills; dropping any
            // captured fill guards a rejected command from leaking history.
            fills: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct BatchJournal {
    accounts: FxHashMap<AccountKey, Option<Fixed>>,
    holds: FxHashMap<HoldId, Option<Hold>>,
    orders: FxHashMap<OrderId, Option<OrderIntent>>,
    client_orders: FxHashMap<(UserId, TargetId, ClientKey), Option<OrderId>>,
    client_order_ids: FxHashMap<OrderId, Option<String>>,
    outbox: FxHashMap<(OrderId, OutboxKind), Option<OutboxRecord>>,
    outbox_leases: FxHashMap<(OrderId, OutboxKind), Option<OutboxLease>>,
    outbox_traffic_class: FxHashMap<(OrderId, OutboxKind), Option<u8>>,
    strategy_holds: FxHashMap<HoldId, Option<u64>>,
    sequence_orders: FxHashMap<(TargetId, u64), Option<OrderId>>,
    terminal_orders: FxHashMap<(u64, OrderId), bool>,
    seen_fills: FxHashMap<FillKey, Option<u64>>,
    grid_strategies: FxHashMap<u64, Option<GridStrategyRecord>>,
}

impl BatchJournal {
    fn restore(self, state: &mut LedgerState) {
        for (key, value) in self.accounts {
            match value {
                Some(value) => {
                    state.accounts.insert(key, value);
                }
                None => {
                    state.accounts.remove(&key);
                }
            }
        }
        for (key, value) in self.holds {
            match value {
                Some(value) => {
                    state.holds.insert(key, value);
                }
                None => {
                    state.holds.remove(&key);
                }
            }
        }
        for (key, value) in self.orders {
            match value {
                Some(value) => {
                    state.orders.insert(key, value);
                }
                None => {
                    state.orders.remove(&key);
                }
            }
        }
        for (key, value) in self.client_orders {
            match value {
                Some(value) => {
                    state.client_orders.insert(key, value);
                }
                None => {
                    state.client_orders.remove(&key);
                }
            }
        }
        for (key, value) in self.client_order_ids {
            match value {
                Some(value) => {
                    state.client_order_ids.insert(key, value);
                }
                None => {
                    state.client_order_ids.remove(&key);
                }
            }
        }
        for (key, value) in self.outbox {
            match value {
                Some(value) => {
                    state.outbox.insert(key, value);
                }
                None => {
                    state.outbox.remove(&key);
                }
            }
        }
        for (key, value) in self.outbox_leases {
            match value {
                Some(value) => {
                    state.outbox_leases.insert(key, value);
                }
                None => {
                    state.outbox_leases.remove(&key);
                }
            }
        }
        for (key, value) in self.outbox_traffic_class {
            match value {
                Some(value) => {
                    state.outbox_traffic_class.insert(key, value);
                }
                None => {
                    state.outbox_traffic_class.remove(&key);
                }
            }
        }
        for (key, value) in self.strategy_holds {
            match value {
                Some(value) => {
                    state.strategy_holds.insert(key, value);
                }
                None => {
                    state.strategy_holds.remove(&key);
                }
            }
        }
        for (key, value) in self.sequence_orders {
            match value {
                Some(value) => {
                    state.sequence_orders.insert(key, value);
                }
                None => {
                    state.sequence_orders.remove(&key);
                }
            }
        }
        for (key, present) in self.terminal_orders {
            if present {
                state.terminal_orders.insert(key);
            } else {
                state.terminal_orders.remove(&key);
            }
        }
        for (key, value) in self.seen_fills {
            match value {
                Some(value) => {
                    state.seen_fills.insert(key, value);
                }
                None => {
                    state.seen_fills.remove(&key);
                }
            }
        }
        for (key, value) in self.grid_strategies {
            match value {
                Some(value) => {
                    state.grid_strategies.insert(key, value);
                }
                None => {
                    state.grid_strategies.remove(&key);
                }
            }
        }
    }
}

/// A short advisory claim held by one dispatcher. The lease is replicated and
/// survives a leader change/snapshot; an expired lease is reclaimable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxLease {
    pub owner: u64,
    pub expires_at_ms: u64,
}

/// Cheap scalar view of the replicated state for the status listener.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LedgerStats {
    pub seq: u64,
    pub account_rows: usize,
    pub holds: usize,
    pub orders: usize,
    pub outbox: usize,
    pub outbox_pending: usize,
    pub outbox_quarantined: usize,
    /// Quarantined Submit records whose order has no engine sequence. These
    /// can be bulk-rejected after the operator confirms the engine has no
    /// order; the hold is released by `RejectOrder`.
    pub outbox_quarantined_unbound: usize,
    /// Quarantined Cancel/Amend records, or Submit records with an engine
    /// sequence. They still need per-order rebind/cancel reconciliation.
    pub outbox_quarantined_bound: usize,
    /// Sequence gap between the oldest Pending record and the applied head.
    /// This is the same clock the dispatcher uses to quarantine a record that
    /// may outlive the engine submission-dedupe window.
    pub outbox_oldest_lag_seqs: u64,
    /// Replicated close-only target gates.
    pub targets_close_only: usize,
    /// Active advisory dispatcher claims in this process.
    pub outbox_leases: usize,
    /// Retained terminal orders (bounded by `MAX_TERMINAL_ORDERS`).
    pub terminal_orders: usize,
    /// Highest terminal sequence removed by retention; 0 means none.
    pub terminal_watermark: u64,
}

impl LedgerState {
    /// Enables projection delta capture for subsequent `apply` calls.
    pub fn enable_projection_journal(&mut self) {
        self.projection_enabled = true;
    }

    /// Drains projection entries produced since the last drain.
    pub fn take_projection_entries(&mut self) -> Vec<ProjectionEntry> {
        std::mem::take(&mut self.pending_projection)
    }

    /// Complete sorted projection rows at the current sequence.
    pub fn projection_snapshot(&self) -> ProjectionSnapshot {
        let mut snapshot = self.projection_snapshot_unsorted();
        snapshot.sort();
        snapshot
    }

    /// Copies the projection rows without sorting. The caller can release the
    /// state lock before the O(n log n) sort and encoding.
    pub fn projection_snapshot_unsorted(&self) -> ProjectionSnapshot {
        let accounts = self
            .accounts
            .iter()
            .map(|(k, v)| (*k, *v))
            .collect::<Vec<_>>();
        let holds = self.holds.iter().map(|(k, v)| (*k, *v)).collect::<Vec<_>>();
        let orders = self
            .orders
            .iter()
            .map(|(id, intent)| {
                (
                    *id,
                    ProjectedOrder {
                        intent: *intent,
                        client_order_id: self.client_order_ids.get(id).cloned(),
                    },
                )
            })
            .collect::<Vec<_>>();
        let outbox = self
            .outbox
            .iter()
            .map(|(k, v)| (*k, *v))
            .collect::<Vec<_>>();
        ProjectionSnapshot {
            seq: self.seq,
            accounts,
            holds,
            orders,
            outbox,
        }
    }

    fn projection_delta(&self, touched: ProjectionTouched) -> ProjectionDelta {
        let accounts = touched
            .accounts
            .into_iter()
            .map(|key| (key, self.accounts.get(&key).copied()))
            .collect();
        let holds = touched
            .holds
            .into_iter()
            .map(|key| (key, self.holds.get(&key).copied()))
            .collect();
        let mut order_history = Vec::with_capacity(touched.orders.len());
        for key in &touched.orders {
            if let Some(intent) = self.orders.get(key).copied() {
                order_history.push((
                    *key,
                    ProjectedOrder {
                        intent,
                        client_order_id: self.client_order_ids.get(key).cloned(),
                    },
                ));
            } else if let Some(previous) = touched.removed_orders.get(key).cloned() {
                order_history.push((*key, previous));
            }
        }
        let orders = touched
            .orders
            .into_iter()
            .map(|key| {
                (
                    key,
                    self.orders.get(&key).copied().map(|intent| ProjectedOrder {
                        intent,
                        client_order_id: self.client_order_ids.get(&key).cloned(),
                    }),
                )
            })
            .collect();
        let outbox = touched
            .outbox
            .into_iter()
            .map(|key| (key, self.outbox.get(&key).copied()))
            .collect();
        let mut delta = ProjectionDelta {
            accounts,
            holds,
            orders,
            outbox,
            order_history,
            fills: touched.fills,
        };
        delta.sort();
        delta
    }

    fn record_projected_fill(&mut self, fill: ProjectedFill) {
        if let Some(touched) = self.projection_touched.as_mut() {
            touched.fills.push(fill);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn projected_fill_from_orders(
        &self,
        target: TargetId,
        engine_id: u64,
        event_id: EventId,
        order: &OrderIntent,
        order_sequence: u64,
        side: OrderSide,
        is_maker: bool,
        price: Fixed,
        volume: Fixed,
        notional: Fixed,
        fee: Fixed,
        fee_asset: AssetId,
        realized_pnl: Fixed,
        time_ms: u64,
    ) -> ProjectedFill {
        ProjectedFill {
            target,
            engine_id,
            log_index: event_id.log_index,
            ordinal: event_id.ordinal,
            order_id: order.id,
            order_sequence,
            user: order.user,
            client_order_id: self.client_order_ids.get(&order.id).cloned(),
            side,
            is_maker,
            price,
            volume,
            notional,
            fee,
            fee_asset,
            realized_pnl,
            time_ms,
        }
    }

    fn record_projection_entry(
        &mut self,
        command: &LedgerCommand,
        response: &LedgerResponse,
        touched: ProjectionTouched,
    ) {
        let delta = self.projection_delta(touched);
        let mut command_payload = Vec::new();
        let _ = crate::wire::encode_command(command, &mut command_payload);
        let mut response_payload = Vec::new();
        let _ = crate::wire::encode_response(response, &mut response_payload);
        self.pending_projection.push(ProjectionEntry {
            seq: response.seq,
            entry_no: 0,
            ok: !matches!(response.outcome, LedgerOutcome::Rejected { .. }),
            command_payload,
            response_payload,
            delta,
        });
    }

    fn begin_batch_undo(&mut self) {
        debug_assert!(self.journal.is_none(), "nested batch undo");
        self.journal = Some(BatchJournal::default());
    }

    fn commit_batch_undo(&mut self) {
        self.journal = None;
    }

    fn rollback_batch_undo(&mut self) {
        if let Some(journal) = self.journal.take() {
            journal.restore(self);
        }
    }

    /// Rewrites projection entries emitted before a batch rollback so their
    /// deltas carry the restored row values. Each entry keeps its own sequence
    /// and response, but keys it touched map to the post-rollback ledger state.
    fn reconcile_rolled_back_projection(&mut self, start: usize) {
        let mut entries = std::mem::take(&mut self.pending_projection);
        let rolled_back: Vec<ProjectionEntry> = entries.drain(start..).collect();
        for mut entry in rolled_back {
            entry.delta = self.projection_delta(ProjectionTouched::from_delta(&entry.delta));
            entries.push(entry);
        }
        self.pending_projection = entries;
    }

    fn journal_account(&mut self, key: AccountKey) {
        if let Some(touched) = self.projection_touched.as_mut() {
            touched.accounts.insert(key);
        }
        let previous = self.accounts.get(&key).copied();
        if let Some(journal) = self.journal.as_mut() {
            journal.accounts.entry(key).or_insert(previous);
        }
    }

    fn journal_hold(&mut self, key: HoldId) {
        if let Some(touched) = self.projection_touched.as_mut() {
            touched.holds.insert(key);
        }
        let previous = self.holds.get(&key).copied();
        if let Some(journal) = self.journal.as_mut() {
            journal.holds.entry(key).or_insert(previous);
        }
    }

    fn journal_order(&mut self, key: OrderId) {
        if let Some(touched) = self.projection_touched.as_mut() {
            touched.orders.insert(key);
        }
        let previous = self.orders.get(&key).copied();
        if let Some(journal) = self.journal.as_mut() {
            journal.orders.entry(key).or_insert(previous);
        }
    }

    fn journal_client_order(&mut self, key: (UserId, TargetId, ClientKey)) {
        let previous = self.client_orders.get(&key).copied();
        if let Some(journal) = self.journal.as_mut() {
            journal.client_orders.entry(key).or_insert(previous);
        }
    }

    fn journal_client_order_id(&mut self, key: OrderId) {
        if let Some(touched) = self.projection_touched.as_mut() {
            touched.orders.insert(key);
        }
        let previous = self.client_order_ids.get(&key).cloned();
        if let Some(journal) = self.journal.as_mut() {
            journal.client_order_ids.entry(key).or_insert(previous);
        }
    }

    fn journal_outbox(&mut self, key: (OrderId, OutboxKind)) {
        if let Some(touched) = self.projection_touched.as_mut() {
            touched.outbox.insert(key);
        }
        let previous = self.outbox.get(&key).copied();
        let lease = self.outbox_leases.get(&key).copied();
        let traffic_class = self.outbox_traffic_class.get(&key).copied();
        if let Some(journal) = self.journal.as_mut() {
            journal.outbox.entry(key).or_insert(previous);
            journal.outbox_leases.entry(key).or_insert(lease);
            journal
                .outbox_traffic_class
                .entry(key)
                .or_insert(traffic_class);
        }
    }

    fn journal_strategy_hold(&mut self, key: HoldId) {
        let previous = self.strategy_holds.get(&key).copied();
        if let Some(journal) = self.journal.as_mut() {
            journal.strategy_holds.entry(key).or_insert(previous);
        }
    }

    fn journal_sequence(&mut self, key: (TargetId, u64)) {
        let previous = self.sequence_orders.get(&key).copied();
        if let Some(journal) = self.journal.as_mut() {
            journal.sequence_orders.entry(key).or_insert(previous);
        }
    }

    fn journal_terminal(&mut self, key: (u64, OrderId)) {
        let present = self.terminal_orders.contains(&key);
        if let Some(journal) = self.journal.as_mut() {
            journal.terminal_orders.entry(key).or_insert(present);
        }
    }

    fn journal_seen_fill(&mut self, key: FillKey) {
        let previous = self.seen_fills.get(&key).copied();
        if let Some(journal) = self.journal.as_mut() {
            journal.seen_fills.entry(key).or_insert(previous);
        }
    }

    fn journal_grid_strategy(&mut self, key: u64) {
        let previous = self.grid_strategies.get(&key).cloned();
        if let Some(journal) = self.journal.as_mut() {
            journal.grid_strategies.entry(key).or_insert(previous);
        }
    }
    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn stats(&self) -> LedgerStats {
        // The account/hold/order counters are O(1) reads. The outbox scan is
        // proportional to the retained records and only runs on a status
        // scrape; it keeps the quarantine signal visible without a replicated
        // counter that every transition would have to maintain.
        let mut outbox_pending = 0usize;
        let mut outbox_quarantined = 0usize;
        let mut outbox_quarantined_unbound = 0usize;
        let mut outbox_quarantined_bound = 0usize;
        let mut oldest_pending = None;
        for record in self.outbox.values() {
            match record.state {
                OutboxState::Pending => {
                    outbox_pending += 1;
                    oldest_pending =
                        Some(oldest_pending.map_or(record.seq, |seq: u64| seq.min(record.seq)));
                }
                OutboxState::Quarantined => {
                    outbox_quarantined += 1;
                    let unbound = record.kind == OutboxKind::Submit
                        && self.orders.get(&record.order_id).is_some_and(|order| {
                            order.state == OrderState::Unknown && order.engine_sequence.is_none()
                        });
                    if unbound {
                        outbox_quarantined_unbound += 1;
                    } else {
                        outbox_quarantined_bound += 1;
                    }
                }
                OutboxState::Done | OutboxState::Dead => {}
            }
        }
        LedgerStats {
            seq: self.seq,
            account_rows: self.accounts.len(),
            holds: self.holds.len(),
            orders: self.orders.len(),
            outbox: self.outbox.len(),
            outbox_pending,
            outbox_quarantined,
            outbox_quarantined_unbound,
            outbox_quarantined_bound,
            outbox_oldest_lag_seqs: oldest_pending.map_or(0, |seq| self.seq.saturating_sub(seq)),
            targets_close_only: self.target_status.len(),
            outbox_leases: self.outbox_leases.len(),
            terminal_orders: self.terminal_orders.len(),
            terminal_watermark: self.terminal_watermark,
        }
    }

    pub fn accounts(&self) -> &FxHashMap<AccountKey, Fixed> {
        &self.accounts
    }

    pub fn holds(&self) -> &FxHashMap<HoldId, Hold> {
        &self.holds
    }

    pub fn orders(&self) -> &FxHashMap<OrderId, OrderIntent> {
        &self.orders
    }

    /// Deterministically ordered compact projection for reconciliation.
    /// `target == 0` means every target. Terminal intents are excluded unless
    /// requested; a missing hold is reported as zero remaining.
    pub fn reconcile_orders(
        &self,
        target: TargetId,
        include_terminal: bool,
        limit: usize,
    ) -> Vec<ReconcileOrder> {
        let mut rows: Vec<ReconcileOrder> = self
            .orders
            .values()
            .filter(|order| target == 0 || order.target == target)
            .filter(|order| include_terminal || !order.state.is_terminal())
            .map(|order| ReconcileOrder {
                id: order.id,
                target: order.target,
                user: order.user,
                side: order.side,
                price: order.price,
                volume: order.volume,
                filled_volume: order.filled_volume,
                hold_id: order.hold_id,
                hold_amount: order.hold_amount,
                hold_remaining: self
                    .holds
                    .get(&order.hold_id)
                    .filter(|hold| hold.order_id == Some(order.id))
                    .map_or(Fixed::ZERO, |hold| hold.remaining),
                stop_price: order.engine_order.stop_price,
                state: order.state,
                engine_id: order.engine_id,
                engine_sequence: order.engine_sequence,
                created_seq: order.created_seq,
                updated_seq: order.updated_seq,
            })
            .collect();
        rows.sort_unstable_by_key(|order| (order.engine_sequence.unwrap_or(u64::MAX), order.id));
        rows.truncate(limit.clamp(1, 100_000));
        rows
    }

    pub fn outbox(&self) -> &FxHashMap<(OrderId, OutboxKind), OutboxRecord> {
        &self.outbox
    }

    /// Unbound Submit records that the dispatcher quarantined because the
    /// engine's retained submission lookup missed. They are the only
    /// quarantined records safe to bulk-reject after an operator confirms the
    /// engine has no order; a bounded order id page keeps the console action
    /// cheap even on a large cell.
    pub fn quarantined_unbound_orders(&self, target: TargetId, limit: usize) -> Vec<OrderId> {
        let mut ids: Vec<(u64, OrderId)> = self
            .orders
            .values()
            .filter(|order| {
                order.state == OrderState::Unknown
                    && order.engine_sequence.is_none()
                    && (target == 0 || order.target == target)
                    && self
                        .outbox
                        .get(&(order.id, OutboxKind::Submit))
                        .is_some_and(|record| record.state == OutboxState::Quarantined)
            })
            .map(|order| (order.updated_seq, order.id))
            .collect();
        ids.sort_unstable();
        ids.truncate(limit);
        ids.into_iter().map(|(_, order_id)| order_id).collect()
    }

    /// Quarantined record counts as `(unbound submit records, bound/manual
    /// records)`. The first group is eligible for the bulk console cleanup;
    /// the second still needs per-order rebind/cancel reconciliation.
    pub fn quarantined_counts(&self, target: TargetId) -> (usize, usize) {
        let mut unbound = 0usize;
        let mut bound = 0usize;
        for ((order_id, kind), record) in &self.outbox {
            if record.state != OutboxState::Quarantined {
                continue;
            }
            let Some(order) = self.orders.get(order_id) else {
                continue;
            };
            if target != 0 && order.target != target {
                continue;
            }
            if *kind == OutboxKind::Submit
                && order.state == OrderState::Unknown
                && order.engine_sequence.is_none()
            {
                unbound += 1;
            } else {
                bound += 1;
            }
        }
        (unbound, bound)
    }

    pub fn target_status(&self) -> &BTreeMap<TargetId, TargetStatus> {
        &self.target_status
    }

    pub fn order(&self, order_id: OrderId) -> Option<&OrderIntent> {
        self.orders.get(&order_id)
    }

    pub fn client_order(
        &self,
        user: UserId,
        target: TargetId,
        client_key: ClientKey,
    ) -> Option<&OrderIntent> {
        self.client_orders
            .get(&(user, target, client_key))
            .and_then(|order_id| self.orders.get(order_id))
    }

    pub fn order_by_sequence(&self, target: TargetId, sequence: u64) -> Option<&OrderIntent> {
        self.sequence_orders
            .get(&(target, sequence))
            .and_then(|order_id| self.orders.get(order_id))
    }

    pub fn engine_cursor(&self, target: TargetId, engine_id: u64) -> Option<EventId> {
        self.engine_cursors.get(&(target, engine_id)).copied()
    }

    /// All replicated ingestion cursors, for the operational console.
    pub fn engine_cursors(&self) -> &FxHashMap<(TargetId, u64), EventId> {
        &self.engine_cursors
    }

    pub fn order_view(&self, order_id: OrderId) -> Option<OrderView> {
        let order = *self.orders.get(&order_id)?;
        Some(OrderView {
            order,
            submit: self
                .outbox
                .get(&(order_id, OutboxKind::Submit))
                .map(|record| record.state)
                .unwrap_or(OutboxState::Done),
            cancel: self
                .outbox
                .get(&(order_id, OutboxKind::Cancel))
                .map(|record| record.state),
            amend: self
                .outbox
                .get(&(order_id, OutboxKind::Amend))
                .map(|record| record.state),
            client_order_id: self.client_order_ids.get(&order_id).cloned(),
        })
    }

    /// Preview one `WaitOrders` predicate without cloning a still-pending
    /// view. Returns the view only once the requested completion predicate is
    /// satisfied; the same predicate backs the BFF wait/fail fast behavior.
    pub fn wait_order_view(&self, wait: &crate::types::WaitOrder) -> Option<OrderView> {
        let order = *self.orders.get(&wait.order_id)?;
        let submit = self
            .outbox
            .get(&(wait.order_id, OutboxKind::Submit))
            .map(|record| record.state)
            .unwrap_or(OutboxState::Done);
        let cancel = self
            .outbox
            .get(&(wait.order_id, OutboxKind::Cancel))
            .map(|record| record.state);
        let amend = self
            .outbox
            .get(&(wait.order_id, OutboxKind::Amend))
            .map(|record| record.state);
        let pending = if order.state.is_terminal() {
            false
        } else {
            match wait.kind {
                OutboxKind::Submit => {
                    submit == OutboxState::Pending && order.state == OrderState::PendingSubmit
                }
                OutboxKind::Cancel => cancel == Some(OutboxState::Pending) && order.cancel_pending,
                OutboxKind::Amend => order.pending_amend.is_some(),
            }
        };
        let settled = !pending && (wait.kind != OutboxKind::Amend || order.pending_amend.is_none());
        if !settled {
            return None;
        }
        Some(OrderView {
            order,
            submit,
            cancel,
            amend,
            client_order_id: self.client_order_ids.get(&wait.order_id).cloned(),
        })
    }

    /// Durable original client order id for an intent, when one was supplied.
    pub fn client_order_id(&self, order_id: OrderId) -> Option<&str> {
        self.client_order_ids.get(&order_id).map(String::as_str)
    }

    /// Outbox records in ledger sequence order, capped at `limit`.
    pub fn outbox_page(&self, limit: usize) -> Vec<OutboxRecord> {
        let mut records = self.outbox.values().copied().collect::<Vec<_>>();
        records.sort_unstable_by_key(|record| (record.seq, record.order_id, record.kind));
        records.truncate(limit);
        records
    }

    pub fn pending_outbox(&self, limit: usize) -> Vec<OutboxRecord> {
        let mut records = self
            .outbox
            .values()
            .copied()
            .filter(|record| record.state == OutboxState::Pending)
            .collect::<Vec<_>>();
        records.sort_unstable_by_key(|record| (record.seq, record.order_id, record.kind));
        records.truncate(limit);
        records
    }

    /// Non-terminal intents whose amend has been sent to the engine but is
    /// still awaiting an `Amended` event confirmation. Includes legacy records
    /// whose amend outbox was already marked `Done`, so the dispatcher can
    /// reconcile an event that was lost or never emitted. Records whose amend
    /// outbox is still `Pending` are still owned by the normal dispatch path.
    pub fn pending_amends(&self, limit: usize) -> Vec<OrderView> {
        let mut rows: Vec<(u64, OrderId)> = self
            .orders
            .values()
            .filter(|order| !order.state.is_terminal() && order.pending_amend.is_some())
            .filter(|order| {
                self.outbox
                    .get(&(order.id, OutboxKind::Amend))
                    .is_none_or(|record| record.state != OutboxState::Pending)
            })
            .map(|order| (order.updated_seq, order.id))
            .collect();
        rows.sort_unstable();
        rows.truncate(limit);
        rows.into_iter()
            .filter_map(|(_, order_id)| self.order_view(order_id))
            .collect()
    }

    /// Selects one deterministic outbox page with traffic classes and
    /// reserved capacity for risk/manual rows (#69c). Grid ladder traffic is
    /// capped so it cannot consume the reserved slots.
    fn select_outbox_page(
        &self,
        mut records: Vec<OutboxRecord>,
        limit: usize,
    ) -> Vec<OutboxRecord> {
        let limit = limit.max(1);
        records.sort_unstable_by_key(|record| {
            let class = self
                .outbox_traffic_class
                .get(&(record.order_id, record.kind))
                .copied()
                .unwrap_or(crate::grid::TRAFFIC_MANUAL);
            (class, record.seq, record.order_id, record.kind)
        });
        let reserve = (self.grid_policy.reserved_risk_slots as usize).min(limit.saturating_sub(1));
        let grid_cap = limit.saturating_sub(reserve);
        let mut selected = Vec::with_capacity(limit);
        let mut grid_taken = 0usize;
        for record in records {
            if selected.len() >= limit {
                break;
            }
            let class = self
                .outbox_traffic_class
                .get(&(record.order_id, record.kind))
                .copied()
                .unwrap_or(crate::grid::TRAFFIC_MANUAL);
            if class == crate::grid::TRAFFIC_GRID_LADDER {
                if grid_taken >= grid_cap {
                    continue;
                }
                grid_taken += 1;
            }
            selected.push(record);
        }
        selected
    }

    /// Read-only preview of the records `claim_outbox` would take for this
    /// worker at `now_ms`. `AwaitPending` uses the stricter
    /// [`Self::claimable_outbox_for_wait`] so a dispatcher does not wake on its
    /// own in-flight lease.
    pub fn claimable_outbox(
        &self,
        worker: u64,
        now_ms: u64,
        limit: usize,
        targets: &[TargetId],
    ) -> Vec<OutboxRecord> {
        let records = self
            .outbox
            .values()
            .copied()
            .filter(|record| self.record_claimable(record, worker, now_ms, targets))
            .collect::<Vec<_>>();
        self.select_outbox_page(records, limit)
    }

    /// Read-only preview for `AwaitPending`: active leases are exclusive for
    /// every worker, including the caller. Claiming an in-flight record still
    /// renews its owner's lease, but the idle wait must not immediately wake
    /// the same worker until that lease expires or the record settles.
    pub fn claimable_outbox_for_wait(
        &self,
        _worker: u64,
        now_ms: u64,
        limit: usize,
        targets: &[TargetId],
    ) -> Vec<OutboxRecord> {
        let records = self
            .outbox
            .values()
            .copied()
            .filter(|record| self.record_claimable_for_wait(record, now_ms, targets))
            .collect::<Vec<_>>();
        self.select_outbox_page(records, limit)
    }

    fn record_claimable(
        &self,
        record: &OutboxRecord,
        worker: u64,
        now_ms: u64,
        targets: &[TargetId],
    ) -> bool {
        record.state == OutboxState::Pending
            && (targets.is_empty()
                || self
                    .orders
                    .get(&record.order_id)
                    .is_some_and(|order| targets.contains(&order.target)))
            && self
                .outbox_leases
                .get(&(record.order_id, record.kind))
                .is_none_or(|lease| lease.owner == worker || lease.expires_at_ms <= now_ms)
    }

    fn record_claimable_for_wait(
        &self,
        record: &OutboxRecord,
        now_ms: u64,
        targets: &[TargetId],
    ) -> bool {
        record.state == OutboxState::Pending
            && (targets.is_empty()
                || self
                    .orders
                    .get(&record.order_id)
                    .is_some_and(|order| targets.contains(&order.target)))
            && self
                .outbox_leases
                .get(&(record.order_id, record.kind))
                .is_none_or(|lease| lease.expires_at_ms <= now_ms)
    }

    /// Retires pending outbox records that can never be dispatched again:
    /// their order is gone, terminal, or no longer waiting on that operation.
    /// Legacy states can contain such rows after older transition bugs; they
    /// otherwise stay claimable forever and turn the dispatcher wait loop into
    /// a Raft-write spin.
    fn retire_stale_outbox(&mut self) {
        let records: Vec<(OrderId, OutboxKind)> = self.outbox.keys().copied().collect();
        for (order_id, kind) in records {
            let Some(record) = self.outbox.get(&(order_id, kind)).copied() else {
                continue;
            };
            if record.state != OutboxState::Pending {
                continue;
            }
            let Some(order) = self.orders.get(&order_id) else {
                self.journal_outbox((order_id, kind));
                self.outbox.remove(&(order_id, kind));
                self.outbox_leases.remove(&(order_id, kind));
                continue;
            };
            let (stale, retired) = if order.state.is_terminal() {
                let retired = match kind {
                    OutboxKind::Submit => OutboxState::Done,
                    OutboxKind::Cancel
                        if matches!(order.state, OrderState::Cancelled | OrderState::Expired) =>
                    {
                        OutboxState::Done
                    }
                    OutboxKind::Cancel | OutboxKind::Amend => OutboxState::Dead,
                };
                (true, retired)
            } else {
                let waiting = match kind {
                    OutboxKind::Submit => {
                        matches!(order.state, OrderState::PendingSubmit | OrderState::Unknown)
                    }
                    OutboxKind::Cancel => order.cancel_pending,
                    OutboxKind::Amend => order.pending_amend.is_some(),
                };
                let retired = match kind {
                    OutboxKind::Submit => OutboxState::Done,
                    OutboxKind::Cancel | OutboxKind::Amend => OutboxState::Dead,
                };
                (!waiting, retired)
            };
            if stale {
                self.mark_outbox(order_id, kind, retired);
            }
        }
    }

    /// Claims up to `limit` pending outbox records for `worker`.
    ///
    /// A record is claimable when it has no lease, its lease belongs to the
    /// same worker (renewal), or its lease has expired at `now_ms`. The lease
    /// expiry is saturated so a hostile `now_ms` cannot overflow it. Called
    /// from the replicated `ClaimOutbox` command; the lease is part of the
    /// snapshot and state hash.
    pub fn claim_outbox(
        &mut self,
        worker: u64,
        now_ms: u64,
        lease_ms: u64,
        limit: usize,
        targets: &[TargetId],
    ) -> Vec<OutboxRecord> {
        self.retire_stale_outbox();
        let expires_at_ms = now_ms.saturating_add(lease_ms);
        let records = self
            .outbox
            .values()
            .copied()
            .filter(|record| self.record_claimable(record, worker, now_ms, targets))
            .collect::<Vec<_>>();
        let records = self.select_outbox_page(records, limit);
        for record in &records {
            self.outbox_leases.insert(
                (record.order_id, record.kind),
                OutboxLease {
                    owner: worker,
                    expires_at_ms,
                },
            );
        }
        // Count the claim on the stored record but return the count as it
        // stood before this claim. The dispatcher treats a nonzero value as
        // "an earlier dispatcher may already have written to the engine", so a
        // first-ever claim must still read as zero even though it is being
        // recorded now. The counter is replicated (snapshot v6), so a
        // dispatcher restart keeps the evidence.
        records
            .into_iter()
            .inspect(|record| {
                self.journal_outbox((record.order_id, record.kind));
                if let Some(stored) = self.outbox.get_mut(&(record.order_id, record.kind)) {
                    stored.attempts = stored.attempts.saturating_add(1);
                }
            })
            .collect()
    }

    /// Returns the current lease for a record, if any. Used by tests and the
    /// dispatcher status surface; leases are replicated in snapshot v6.
    pub fn outbox_lease(&self, order_id: OrderId, kind: OutboxKind) -> Option<OutboxLease> {
        self.outbox_leases.get(&(order_id, kind)).copied()
    }

    pub fn available(&self, user: UserId, asset: AssetId) -> Fixed {
        self.balance(AccountOwner::User(user), asset, Bucket::Available)
    }

    pub fn held(&self, user: UserId, asset: AssetId) -> Fixed {
        self.balance(AccountOwner::User(user), asset, Bucket::Held)
    }

    pub fn balance(&self, owner: AccountOwner, asset: AssetId, bucket: Bucket) -> Fixed {
        self.accounts
            .get(&AccountKey {
                owner,
                asset,
                bucket,
            })
            .copied()
            .unwrap_or(Fixed::ZERO)
    }

    pub fn account_view(&self, user: UserId, asset: AssetId) -> AccountView {
        AccountView {
            available: self.available(user, asset),
            held: self.held(user, asset),
            seq: self.seq,
        }
    }

    /// Applies one command and returns its response. `seq` is consumed for
    /// every command, including a rejected one, so the ledger has a total
    /// order independent of success.
    pub fn apply(&mut self, command: &LedgerCommand) -> LedgerResponse {
        // A batch is one Raft entry, not one state transition: apply every
        // sub-command exactly as if it had been its own entry, so each keeps
        // its own sequence and response. The wrapper consumes no sequence.
        if let LedgerCommand::Batch { commands } = command {
            let placement_batch = !commands.is_empty()
                && commands.iter().all(|command| {
                    matches!(
                        command,
                        LedgerCommand::PlaceIntent { .. }
                            | LedgerCommand::PlaceIntentWithClientOrderId { .. }
                    )
                });
            let projection_start = self.pending_projection.len();
            if placement_batch {
                self.begin_batch_undo();
            }
            let batch: Vec<LedgerResponse> =
                commands.iter().map(|command| self.apply(command)).collect();
            if placement_batch {
                if batch
                    .iter()
                    .any(|response| matches!(response.outcome, LedgerOutcome::Rejected { .. }))
                {
                    self.rollback_batch_undo();
                    if self.projection_enabled {
                        self.reconcile_rolled_back_projection(projection_start);
                    }
                } else {
                    self.commit_batch_undo();
                }
            }
            return LedgerResponse {
                seq: self.seq,
                outcome: LedgerOutcome::Batch {
                    applied: batch.len() as u32,
                },
                records: Vec::new(),
                batch,
            };
        }

        self.seq = self.seq.saturating_add(1);
        let seq = self.seq;
        let capture = self.projection_enabled;
        if capture {
            self.projection_touched = Some(ProjectionTouched::default());
        }

        let response = if let LedgerCommand::ClaimOutbox {
            worker,
            now_ms,
            lease_ms,
            limit,
            targets,
        } = command
        {
            self.retire_fenced_grid_submits();
            let records = self.claim_outbox(*worker, *now_ms, *lease_ms, *limit as usize, targets);
            LedgerResponse {
                seq,
                outcome: LedgerOutcome::OutboxClaimed,
                records,
                batch: Vec::new(),
            }
        } else {
            match self.apply_inner(command, seq) {
                Ok(outcome) => LedgerResponse {
                    seq,
                    outcome,
                    records: Vec::new(),
                    batch: Vec::new(),
                },
                Err(code) => LedgerResponse {
                    seq,
                    outcome: LedgerOutcome::Rejected { code },
                    records: Vec::new(),
                    batch: Vec::new(),
                },
            }
        };
        if capture {
            let mut touched = self.projection_touched.take().unwrap_or_default();
            if matches!(response.outcome, LedgerOutcome::Rejected { .. }) {
                // A rolled-back settlement batch must not leak fill rows even
                // though its inner fill apply recorded them before undo.
                touched.fills.clear();
            }
            self.record_projection_entry(command, &response, touched);
        }
        response
    }

    fn apply_inner(
        &mut self,
        command: &LedgerCommand,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        match command {
            LedgerCommand::PlaceIntent {
                order_id,
                client_key,
                user,
                target,
                side,
                base_asset,
                quote_asset,
                price,
                volume,
                hold_id,
                hold_asset,
                hold_amount,
                engine_order,
            } => self.place_intent(
                *order_id,
                *client_key,
                *user,
                *target,
                *side,
                *base_asset,
                *quote_asset,
                *price,
                *volume,
                *hold_id,
                *hold_asset,
                *hold_amount,
                *engine_order,
                None,
                seq,
            ),
            LedgerCommand::PlaceIntentWithClientOrderId {
                order_id,
                client_key,
                user,
                target,
                side,
                base_asset,
                quote_asset,
                price,
                volume,
                hold_id,
                hold_asset,
                hold_amount,
                client_order_id,
                engine_order,
            } => self.place_intent(
                *order_id,
                *client_key,
                *user,
                *target,
                *side,
                *base_asset,
                *quote_asset,
                *price,
                *volume,
                *hold_id,
                *hold_asset,
                *hold_amount,
                *engine_order,
                Some(client_order_id.as_str()),
                seq,
            ),
            LedgerCommand::CancelIntent { order_id } => self.cancel_intent(*order_id, seq),
            LedgerCommand::AmendIntent {
                order_id,
                new_price,
                new_volume,
                new_hold_amount,
            } => self.amend_intent(*order_id, *new_price, *new_volume, *new_hold_amount, seq),
            LedgerCommand::BindOrder {
                order_id,
                engine_id,
                engine_sequence,
            } => self.bind_order(*order_id, *engine_id, *engine_sequence, seq),
            LedgerCommand::BindOrders { engine_id, binds } => {
                self.bind_orders(*engine_id, binds, seq)
            }
            LedgerCommand::BindAndFinish {
                order_id,
                engine_id,
                engine_sequence,
                state,
            } => self.bind_and_finish(*order_id, *engine_id, *engine_sequence, *state, seq),
            LedgerCommand::QuarantineOutbox {
                order_id,
                kind,
                reason,
            } => self.quarantine_outbox(*order_id, *kind, reason, seq),
            LedgerCommand::SetTargetStatus {
                target,
                close_only,
                reason,
            } => self.set_target_status(*target, *close_only, reason, seq),
            // `apply` intercepts claims so it can return the claimed records;
            // this arm keeps the command enum exhaustive for direct callers.
            LedgerCommand::ClaimOutbox { .. } => Ok(LedgerOutcome::OutboxClaimed),
            LedgerCommand::RejectOrder { order_id } => {
                self.finish_order(*order_id, OrderState::Rejected, seq)
            }
            LedgerCommand::CancelOrder { order_id } => {
                self.finish_order(*order_id, OrderState::Cancelled, seq)
            }
            LedgerCommand::ExpireOrder { order_id } => {
                self.finish_order(*order_id, OrderState::Expired, seq)
            }
            LedgerCommand::ConfirmAmend { order_id } => self.confirm_amend(*order_id, seq),
            LedgerCommand::RejectAmend { order_id } => self.reject_amend(*order_id, seq),
            LedgerCommand::AckAmendDispatch { order_id } => self.ack_amend_dispatch(*order_id, seq),
            LedgerCommand::ReconcileAmend {
                order_id,
                engine_id,
                engine_sequence,
            } => self.reconcile_amend(*order_id, *engine_id, *engine_sequence, seq),
            LedgerCommand::SettleBatch {
                settlement_id,
                fills,
            } => self.settle_batch(*settlement_id, fills, seq),
            LedgerCommand::ApplyEngineEvents {
                target,
                engine_id,
                events,
            } => self.apply_engine_events(*target, *engine_id, events, seq),
            LedgerCommand::ApplySpotPostings {
                target,
                engine_id,
                cursor,
                postings,
            } => self.apply_postings(*target, *engine_id, *cursor, postings, seq),
            LedgerCommand::SettleFill {
                event,
                taker_order,
                maker_order,
                price,
                volume,
                notional,
                taker_fee,
                taker_fee_asset,
                maker_fee,
                maker_fee_asset,
            } => self.settle_fill(
                *event,
                *taker_order,
                *maker_order,
                *price,
                *volume,
                *notional,
                *taker_fee,
                *taker_fee_asset,
                *maker_fee,
                *maker_fee_asset,
                seq,
            ),
            LedgerCommand::CreateGrid {
                client_strategy_id,
                user,
                target,
                symbol_id,
                params,
                risk,
                reference_price,
                trigger,
                created_ts_ms,
            } => self.apply_create_grid(
                client_strategy_id,
                *user,
                *target,
                *symbol_id,
                params,
                risk,
                *reference_price,
                *trigger,
                *created_ts_ms,
                seq,
            ),
            LedgerCommand::FenceGrid {
                user,
                strategy_id,
                fence_target,
                reason,
                client_command_id,
            } => self.apply_fence_grid(
                *user,
                *strategy_id,
                *fence_target,
                *reason,
                client_command_id,
                seq,
            ),
            LedgerCommand::ResumeGrid {
                user,
                strategy_id,
                client_command_id,
            } => self.apply_resume_grid(*user, *strategy_id, client_command_id, seq),
            LedgerCommand::ApplyGridObservation {
                user,
                strategy_id,
                decision_id,
                epoch,
                revision,
                kind,
                price,
                source,
            } => self.apply_grid_observation(
                *user,
                *strategy_id,
                *decision_id,
                *epoch,
                *revision,
                *kind,
                *price,
                *source,
                seq,
            ),
            LedgerCommand::TransferStrategyFund {
                user,
                strategy_id,
                direction,
                asset,
                amount,
                client_transfer_id,
                expected_revision,
            } => self.apply_transfer_strategy_fund(
                *user,
                *strategy_id,
                *direction,
                *asset,
                *amount,
                client_transfer_id,
                *expected_revision,
                seq,
            ),
            LedgerCommand::SetGridPolicy {
                enabled,
                max_grids_per_user,
                max_children_per_grid,
                max_active_grids,
            } => self.apply_set_grid_policy(
                *enabled,
                *max_grids_per_user,
                *max_children_per_grid,
                *max_active_grids,
            ),
            LedgerCommand::PauseAllGrids { target, fence } => {
                self.apply_pause_all_grids(*target, *fence, seq)
            }
            LedgerCommand::SetGridAdmissionPolicy {
                enabled,
                max_grids_per_user,
                max_children_per_grid,
                max_active_grids,
                max_grids_per_symbol,
                max_same_fingerprint,
                max_trigger_bucket,
                max_tp_sl_bucket,
                price_bucket_ticks,
                max_grid_children_per_user,
                max_grid_children_per_symbol,
                reserved_risk_slots,
                entries_enabled,
            } => self.apply_set_grid_admission_policy(
                *enabled,
                *max_grids_per_user,
                *max_children_per_grid,
                *max_active_grids,
                *max_grids_per_symbol,
                *max_same_fingerprint,
                *max_trigger_bucket,
                *max_tp_sl_bucket,
                *price_bucket_ticks,
                *max_grid_children_per_user,
                *max_grid_children_per_symbol,
                *reserved_risk_slots,
                *entries_enabled,
            ),
            LedgerCommand::ApplyGridObservationWithEvidence {
                user,
                strategy_id,
                decision_id,
                epoch,
                revision,
                kind,
                price,
                source,
                evidence,
            } => self.apply_grid_observation_with_evidence(
                *user,
                *strategy_id,
                *decision_id,
                *epoch,
                *revision,
                *kind,
                *price,
                *source,
                Some(evidence.as_str()),
                seq,
            ),
            LedgerCommand::UpdateGridRisk {
                user,
                strategy_id,
                take_profit,
                stop_loss,
                range_action,
                expected_revision,
            } => self.apply_update_grid_risk(
                *user,
                *strategy_id,
                *take_profit,
                *stop_loss,
                *range_action,
                *expected_revision,
                seq,
            ),
            LedgerCommand::ReconcileGridChildren { user, strategy_id } => {
                self.apply_reconcile_grid_children(*user, *strategy_id, seq)
            }
            // `apply` expands batches before dispatching here.
            LedgerCommand::Batch { .. } => Ok(LedgerOutcome::Batch { applied: 0 }),
            _ => {
                let (user, asset) = self.apply_simple(command)?;
                Ok(LedgerOutcome::Applied {
                    available: self.available(user, asset),
                    held: self.held(user, asset),
                })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn place_intent(
        &mut self,
        order_id: OrderId,
        client_key: ClientKey,
        user: UserId,
        target: TargetId,
        side: OrderSide,
        base_asset: AssetId,
        quote_asset: AssetId,
        price: Fixed,
        volume: Fixed,
        hold_id: HoldId,
        hold_asset: AssetId,
        hold_amount: Fixed,
        engine_order: Order,
        client_order_id: Option<&str>,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        if let Some(existing_id) = self.client_orders.get(&(user, target, client_key)).copied() {
            let existing = self
                .orders
                .get(&existing_id)
                .copied()
                .ok_or(LedgerErrorCode::OrderNotFound)?;
            if existing.user != user
                || existing.target != target
                || existing.side != side
                || existing.base_asset != base_asset
                || existing.quote_asset != quote_asset
                || existing.placement_price != price
                || existing.placement_volume != volume
                || existing.hold_asset != hold_asset
                || existing.placement_hold_amount != hold_amount
                || !same_execution_terms(&existing.engine_order, &engine_order)
            {
                return Err(LedgerErrorCode::DuplicateClientKey);
            }
            if let Some(raw) = client_order_id.filter(|raw| !raw.is_empty()) {
                match self.client_order_ids.get(&existing_id) {
                    Some(stored) if stored != raw => {
                        return Err(LedgerErrorCode::DuplicateClientKey);
                    }
                    None => {
                        self.journal_client_order_id(existing_id);
                        self.client_order_ids.insert(existing_id, raw.to_string());
                    }
                    Some(_) => {}
                }
            }
            return Ok(self.intent_outcome(&existing));
        }
        if self.target_closed(target) {
            return Err(LedgerErrorCode::TargetClosed);
        }
        if self.orders.contains_key(&order_id) {
            return Err(LedgerErrorCode::OrderAlreadyExists);
        }
        if self.holds.contains_key(&hold_id) {
            return Err(LedgerErrorCode::HoldAlreadyExists);
        }
        if base_asset == quote_asset {
            return Err(LedgerErrorCode::InvalidState);
        }
        let expected_hold = match side {
            OrderSide::Buy => quote_asset,
            OrderSide::Sell => base_asset,
        };
        if hold_asset != expected_hold {
            return Err(LedgerErrorCode::InvalidState);
        }
        positive(price)?;
        positive(volume)?;
        positive(hold_amount)?;
        let principal = match side {
            OrderSide::Buy => {
                Fixed::notional(price, volume).ok_or(LedgerErrorCode::InvalidAmount)?
            }
            OrderSide::Sell => volume,
        };
        if hold_amount < principal {
            return Err(LedgerErrorCode::InvalidAmount);
        }

        let available = self.available(user, hold_asset);
        if available < hold_amount {
            return Err(LedgerErrorCode::InsufficientFunds);
        }
        self.post(
            AccountOwner::User(user),
            hold_asset,
            Bucket::Available,
            neg(hold_amount),
        )?;
        self.post(
            AccountOwner::User(user),
            hold_asset,
            Bucket::Held,
            hold_amount,
        )?;
        self.journal_hold(hold_id);
        self.holds.insert(
            hold_id,
            Hold {
                id: hold_id,
                user,
                asset: hold_asset,
                remaining: hold_amount,
                order_id: Some(order_id),
            },
        );

        let order = OrderIntent {
            id: order_id,
            client_key,
            user,
            target,
            side,
            base_asset,
            quote_asset,
            price,
            volume,
            filled_volume: Fixed::ZERO,
            placement_price: price,
            placement_volume: volume,
            placement_hold_amount: hold_amount,
            hold_id,
            hold_asset,
            hold_amount,
            state: OrderState::PendingSubmit,
            cancel_pending: false,
            engine_id: None,
            engine_sequence: None,
            pending_amend: None,
            engine_order,
            created_seq: seq,
            updated_seq: seq,
        };
        self.journal_order(order_id);
        self.orders.insert(order_id, order);
        self.journal_client_order((user, target, client_key));
        self.client_orders
            .insert((user, target, client_key), order_id);
        if let Some(raw) = client_order_id.filter(|raw| !raw.is_empty()) {
            self.journal_client_order_id(order_id);
            self.client_order_ids.insert(order_id, raw.to_string());
        }
        self.journal_outbox((order_id, OutboxKind::Submit));
        self.outbox_leases.remove(&(order_id, OutboxKind::Submit));
        self.outbox.insert(
            (order_id, OutboxKind::Submit),
            OutboxRecord {
                order_id,
                kind: OutboxKind::Submit,
                state: OutboxState::Pending,
                attempts: 0,
                seq,
            },
        );
        Ok(self.intent_outcome(&order))
    }

    fn cancel_intent(
        &mut self,
        order_id: OrderId,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(LedgerErrorCode::OrderNotFound)?;
        if self.is_grid_child(&order) {
            return Err(LedgerErrorCode::GridManagedOrder);
        }
        if order.state == OrderState::Cancelled || order.state == OrderState::Expired {
            return Ok(self.intent_outcome(&order));
        }
        if order.state.is_terminal() {
            return Err(LedgerErrorCode::OrderTerminal);
        }
        // A cancel supersedes a pending amend instead of failing with
        // `amend_pending`. If the amend was never dispatched, reject it and
        // release its reserved delta before queueing the cancel. If the
        // dispatcher may already have written the amend, keep the pending terms
        // and let the ordered `Amended` event confirm them (the dispatcher
        // defers the cancel request until then, so it targets the engine's new
        // price/sequence instead of racing the amend).
        if order.pending_amend.is_some() {
            let maybe_dispatched = self
                .outbox
                .get(&(order_id, OutboxKind::Amend))
                .is_some_and(|record| record.state != OutboxState::Pending || record.attempts > 0);
            if !maybe_dispatched {
                self.reject_amend(order_id, seq)?;
            }
        }
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(LedgerErrorCode::OrderNotFound)?;
        if order.cancel_pending
            && self
                .outbox
                .get(&(order_id, OutboxKind::Cancel))
                .is_some_and(|record| record.state == OutboxState::Pending)
        {
            return Ok(self.intent_outcome(&order));
        }
        self.journal_order(order_id);
        let Some(order) = self.orders.get_mut(&order_id) else {
            return Err(LedgerErrorCode::OrderNotFound);
        };
        order.cancel_pending = true;
        order.updated_seq = seq;
        let updated = *order;
        let outcome = self.intent_outcome(&updated);
        self.journal_outbox((order_id, OutboxKind::Cancel));
        self.outbox_leases.remove(&(order_id, OutboxKind::Cancel));
        self.outbox.insert(
            (order_id, OutboxKind::Cancel),
            OutboxRecord {
                order_id,
                kind: OutboxKind::Cancel,
                state: OutboxState::Pending,
                attempts: 0,
                seq,
            },
        );
        Ok(outcome)
    }

    fn amend_intent(
        &mut self,
        order_id: OrderId,
        new_price: Fixed,
        new_volume: Fixed,
        new_hold_amount: Fixed,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(LedgerErrorCode::OrderNotFound)?;
        if self.is_grid_child(&order) {
            return Err(LedgerErrorCode::GridManagedOrder);
        }
        if order.state.is_terminal() {
            return Err(LedgerErrorCode::OrderTerminal);
        }
        if self.target_closed(order.target) {
            return Err(LedgerErrorCode::TargetClosed);
        }
        if order.cancel_pending {
            return Err(LedgerErrorCode::InvalidState);
        }
        if order.pending_amend.is_some() {
            return Err(LedgerErrorCode::AmendPending);
        }
        positive(new_price)?;
        positive(new_volume)?;
        positive(new_hold_amount)?;

        let previous_hold = order.hold_amount;
        let mut delta_hold = Fixed::ZERO;
        let mut release_pending = Fixed::ZERO;
        if new_hold_amount > previous_hold {
            delta_hold = new_hold_amount
                .checked_sub(previous_hold)
                .ok_or(LedgerErrorCode::InvalidAmount)?;
            let available = self.available(order.user, order.hold_asset);
            if available < delta_hold {
                return Err(LedgerErrorCode::InsufficientFunds);
            }
            self.post(
                self.order_owner(order),
                order.hold_asset,
                Bucket::Available,
                neg(delta_hold),
            )?;
            self.post(
                self.order_owner(order),
                order.hold_asset,
                Bucket::Held,
                delta_hold,
            )?;
            self.journal_hold(order.hold_id);
            if let Some(hold) = self.holds.get_mut(&order.hold_id) {
                let raw = hold
                    .remaining
                    .raw()
                    .checked_add(delta_hold.raw())
                    .ok_or(LedgerErrorCode::InvalidAmount)?;
                hold.remaining = Fixed::from_raw(raw);
            }
        } else if new_hold_amount < previous_hold {
            release_pending = previous_hold
                .checked_sub(new_hold_amount)
                .ok_or(LedgerErrorCode::InvalidAmount)?;
        }

        self.journal_order(order_id);
        let Some(order) = self.orders.get_mut(&order_id) else {
            return Err(LedgerErrorCode::OrderNotFound);
        };
        if delta_hold > Fixed::ZERO {
            order.hold_amount = new_hold_amount;
        }
        order.pending_amend = Some(PendingAmend {
            new_price,
            new_volume,
            target_hold: new_hold_amount,
            previous_price: order.price,
            previous_volume: order.volume,
            previous_hold,
            delta_hold,
            release_pending,
        });
        order.updated_seq = seq;
        let updated = *order;
        let outcome = self.intent_outcome(&updated);
        self.journal_outbox((order_id, OutboxKind::Amend));
        self.outbox_leases.remove(&(order_id, OutboxKind::Amend));
        self.outbox.insert(
            (order_id, OutboxKind::Amend),
            OutboxRecord {
                order_id,
                kind: OutboxKind::Amend,
                state: OutboxState::Pending,
                attempts: 0,
                seq,
            },
        );
        Ok(outcome)
    }

    fn bind_order(
        &mut self,
        order_id: OrderId,
        engine_id: u64,
        engine_sequence: u64,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(LedgerErrorCode::OrderNotFound)?;
        if let Some(existing) = order.engine_sequence
            && existing == engine_sequence
            && order.engine_id == Some(engine_id)
        {
            return Ok(self.intent_outcome(&order));
        }
        if order.state.is_terminal() && order.engine_sequence.is_some() {
            return Err(LedgerErrorCode::OrderTerminal);
        }
        // A terminal intent cannot be reopened by a late engine bind. A fill
        // can arrive before its bind, so only `Filled` is allowed to attach a
        // late sequence; cancelled/rejected intents must stay terminal.
        if order.state.is_terminal() && order.state != OrderState::Filled {
            return Err(LedgerErrorCode::OrderTerminal);
        }
        let target = order.target;
        let conflicting_terminal = if let Some(mapped) = self
            .sequence_orders
            .get(&(target, engine_sequence))
            .copied()
            && mapped != order_id
        {
            let terminal = self
                .orders
                .get(&mapped)
                .is_some_and(|conflict| conflict.state.is_terminal());
            if !terminal {
                return Err(LedgerErrorCode::SequenceAlreadyBound);
            }
            Some(mapped)
        } else {
            None
        };
        let previous_sequence = order.engine_sequence;
        let previous_updated_seq = order.updated_seq;
        let was_terminal = order.state.is_terminal();
        self.journal_order(order_id);
        self.journal_sequence((target, engine_sequence));
        if let Some(previous) = previous_sequence {
            self.journal_sequence((target, previous));
        }
        if was_terminal {
            self.journal_terminal((previous_updated_seq, order_id));
            self.journal_terminal((seq, order_id));
        }
        if let Some(mapped) = conflicting_terminal {
            // A retained terminal order's sequence mapping is no longer needed
            // for lifecycle events. Detach it so a recovered stale submission
            // can take ownership of its live engine sequence instead of
            // retrying `SequenceAlreadyBound` until terminal retention prunes it.
            self.journal_order(mapped);
            if let Some(conflict) = self.orders.get_mut(&mapped) {
                conflict.engine_sequence = None;
            }
        }
        {
            let Some(order) = self.orders.get_mut(&order_id) else {
                return Err(LedgerErrorCode::OrderNotFound);
            };
            if order.state == OrderState::PendingSubmit || order.state == OrderState::Unknown {
                order.state = OrderState::Open;
            }
            order.engine_id = Some(engine_id);
            order.engine_sequence = Some(engine_sequence);
            order.updated_seq = seq;
        }
        // A fill can reach the ledger before the engine write response binds
        // its sequence. The late bind updates `updated_seq` on a terminal
        // order, so keep its retention-index key in sync.
        if was_terminal {
            self.terminal_orders
                .remove(&(previous_updated_seq, order_id));
            self.terminal_orders.insert((seq, order_id));
        }
        if let Some(previous) = previous_sequence
            && previous != engine_sequence
        {
            self.sequence_orders.remove(&(target, previous));
        }
        self.sequence_orders
            .insert((target, engine_sequence), order_id);
        let Some(order) = self.orders.get(&order_id).copied() else {
            return Err(LedgerErrorCode::OrderNotFound);
        };
        let outcome = self.intent_outcome(&order);
        self.mark_outbox(order_id, OutboxKind::Submit, OutboxState::Done);
        Ok(outcome)
    }

    /// Apply a batch of binds in one Raft entry. Everything is validated
    /// against the pre-batch state first, so a conflict cannot leave half the
    /// batch bound.
    fn bind_orders(
        &mut self,
        engine_id: u64,
        binds: &[(OrderId, u64)],
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        if binds.is_empty() {
            return Err(LedgerErrorCode::EmptyBatch);
        }
        let mut orders = FxHashSet::default();
        let mut sequences = FxHashSet::default();
        for &(order_id, engine_sequence) in binds {
            let order = *self
                .orders
                .get(&order_id)
                .ok_or(LedgerErrorCode::OrderNotFound)?;
            if !orders.insert(order_id) {
                return Err(LedgerErrorCode::OrderAlreadyExists);
            }
            if !sequences.insert(engine_sequence) {
                return Err(LedgerErrorCode::SequenceAlreadyBound);
            }
            if let Some(existing) = order.engine_sequence
                && existing == engine_sequence
                && order.engine_id == Some(engine_id)
            {
                continue;
            }
            if order.state.is_terminal() && order.engine_sequence.is_some() {
                return Err(LedgerErrorCode::OrderTerminal);
            }
            if order.state.is_terminal() && order.state != OrderState::Filled {
                return Err(LedgerErrorCode::OrderTerminal);
            }
            if let Some(mapped) = self
                .sequence_orders
                .get(&(order.target, engine_sequence))
                .copied()
                && mapped != order_id
                && !self
                    .orders
                    .get(&mapped)
                    .is_some_and(|conflict| conflict.state.is_terminal())
            {
                return Err(LedgerErrorCode::SequenceAlreadyBound);
            }
        }
        let mut last = None;
        for &(order_id, engine_sequence) in binds {
            let already_bound = self.orders.get(&order_id).is_some_and(|order| {
                order.engine_sequence == Some(engine_sequence) && order.engine_id == Some(engine_id)
            });
            if already_bound {
                self.mark_outbox(order_id, OutboxKind::Submit, OutboxState::Done);
            } else {
                self.bind_order(order_id, engine_id, engine_sequence, seq)?;
            }
            last = Some(order_id);
        }
        let order_id = last.ok_or(LedgerErrorCode::OrderNotFound)?;
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(LedgerErrorCode::OrderNotFound)?;
        Ok(self.intent_outcome(&order))
    }

    /// Record the engine sequence and finish a no-fill order atomically. The
    /// ingestor may process the engine's terminal event before this command
    /// (and ignore it as unbound) or after it (and find the order already in
    /// the same terminal state); both orders are safe.
    fn bind_and_finish(
        &mut self,
        order_id: OrderId,
        engine_id: u64,
        engine_sequence: u64,
        state: OrderState,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        if !matches!(state, OrderState::Cancelled | OrderState::Expired) {
            return Err(LedgerErrorCode::InvalidState);
        }
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(LedgerErrorCode::OrderNotFound)?;
        if order.state == state
            && order.engine_sequence == Some(engine_sequence)
            && order.engine_id == Some(engine_id)
        {
            return Ok(self.intent_outcome(&order));
        }
        if order.state.is_terminal() {
            return Err(LedgerErrorCode::OrderTerminal);
        }
        self.bind_order(order_id, engine_id, engine_sequence, seq)?;
        self.finish_order(order_id, state, seq)
    }

    /// Stop retrying a record that outlived the safe engine dedupe window. The
    /// hold is intentionally retained: the engine may already have the order,
    /// so an operator must reconcile the sequence (rebind) or reject it after
    /// confirming the engine outcome.
    fn quarantine_outbox(
        &mut self,
        order_id: OrderId,
        kind: OutboxKind,
        reason: &str,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        let _ = reason;
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(LedgerErrorCode::OrderNotFound)?;
        if order.state.is_terminal() {
            return Err(LedgerErrorCode::InvalidState);
        }
        self.journal_outbox((order_id, kind));
        let Some(record) = self.outbox.get_mut(&(order_id, kind)) else {
            return Err(LedgerErrorCode::InvalidState);
        };
        if record.state != OutboxState::Pending {
            return Err(LedgerErrorCode::InvalidState);
        }
        record.state = OutboxState::Quarantined;
        self.journal_order(order_id);
        let Some(order) = self.orders.get_mut(&order_id) else {
            return Err(LedgerErrorCode::OrderNotFound);
        };
        order.state = OrderState::Unknown;
        order.updated_seq = seq;
        self.outbox_leases.remove(&(order_id, kind));
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(LedgerErrorCode::OrderNotFound)?;
        Ok(self.intent_outcome(&order))
    }

    /// Applies a close-only gate. The gate is idempotent and only affects
    /// future intents; existing orders can still be cancelled.
    fn set_target_status(
        &mut self,
        target: TargetId,
        close_only: bool,
        reason: &str,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        if close_only {
            self.target_status.insert(
                target,
                TargetStatus {
                    close_only: true,
                    // Bound the replicated reason; console input is operator
                    // supplied and must not grow the snapshot/log unboundedly.
                    reason: reason.chars().take(256).collect(),
                    updated_seq: seq,
                },
            );
        } else {
            self.target_status.remove(&target);
        }
        Ok(LedgerOutcome::TargetStatus { target, close_only })
    }

    fn target_closed(&self, target: TargetId) -> bool {
        self.target_status
            .get(&target)
            .is_some_and(|status| status.close_only)
    }

    fn confirm_amend(
        &mut self,
        order_id: OrderId,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(LedgerErrorCode::OrderNotFound)?;
        self.journal_order(order_id);
        let Some(pending) = order.pending_amend else {
            // The ingestor and the dispatcher can both confirm the same amend
            // (or the ingestor may confirm before a delayed dispatcher retry).
            // The first confirmation is authoritative; the retry is a no-op.
            self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
            return Ok(self.intent_outcome(&order));
        };
        // Reconcile the live hold to the amended target. `amend_intent` may
        // have adjusted it before a fill consumed part of the old hold; the
        // engine amend applies its new open volume after that fill, so the
        // remaining order still needs `target_hold` reserved.
        let current_hold = self
            .holds
            .get(&order.hold_id)
            .map_or(Fixed::ZERO, |hold| hold.remaining);
        if pending.target_hold > current_hold {
            let delta = pending
                .target_hold
                .checked_sub(current_hold)
                .ok_or(LedgerErrorCode::InvalidAmount)?;
            if self.available(order.user, order.hold_asset) < delta {
                return Err(LedgerErrorCode::InsufficientFunds);
            }
            self.post(
                self.order_owner(order),
                order.hold_asset,
                Bucket::Available,
                neg(delta),
            )?;
            self.post(
                self.order_owner(order),
                order.hold_asset,
                Bucket::Held,
                delta,
            )?;
            self.journal_hold(order.hold_id);
            if let Some(hold) = self.holds.get_mut(&order.hold_id) {
                hold.remaining = pending.target_hold;
            } else {
                self.holds.insert(
                    order.hold_id,
                    Hold {
                        id: order.hold_id,
                        user: order.user,
                        asset: order.hold_asset,
                        remaining: pending.target_hold,
                        order_id: Some(order.id),
                    },
                );
            }
        } else if pending.target_hold < current_hold {
            let release = current_hold
                .checked_sub(pending.target_hold)
                .ok_or(LedgerErrorCode::InvalidAmount)?;
            self.release_hold_amount(order.hold_id, release)?;
        }
        let Some(order) = self.orders.get_mut(&order_id) else {
            return Err(LedgerErrorCode::OrderNotFound);
        };
        order.price = pending.new_price;
        order.volume = add_fixed(order.filled_volume, pending.new_volume)?;
        order.hold_amount = pending.target_hold;
        order.pending_amend = None;
        order.updated_seq = seq;
        let updated = *order;
        let outcome = self.intent_outcome(&updated);
        self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
        Ok(outcome)
    }

    fn reject_amend(
        &mut self,
        order_id: OrderId,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(LedgerErrorCode::OrderNotFound)?;
        let pending = order.pending_amend.ok_or(LedgerErrorCode::NoPendingAmend)?;
        self.journal_order(order_id);
        if pending.delta_hold > Fixed::ZERO {
            self.release_hold_amount(order.hold_id, pending.delta_hold)?;
        }
        let Some(order) = self.orders.get_mut(&order_id) else {
            return Err(LedgerErrorCode::OrderNotFound);
        };
        // Fills can consume the original reservation before the rejection.
        // The live hold already reflects those debits and the delta release.
        order.hold_amount = self
            .holds
            .get(&order.hold_id)
            .ok_or(LedgerErrorCode::HoldNotFound)?
            .remaining;
        order.pending_amend = None;
        order.updated_seq = seq;
        let updated = *order;
        let outcome = self.intent_outcome(&updated);
        self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Dead);
        Ok(outcome)
    }

    /// Completes a pending amend from an engine-state read after its ordered
    /// `Amended` event could not be ingested (for example an idempotency-key
    /// collision returned an older response, or the event was lost). The
    /// dispatcher only calls this after the ledger's engine-event cursor has
    /// caught up to the engine's latest event, so no older fill can settle
    /// against the new terms out of order.
    fn reconcile_amend(
        &mut self,
        order_id: OrderId,
        engine_id: u64,
        engine_sequence: u64,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(LedgerErrorCode::OrderNotFound)?;
        if order.state.is_terminal() {
            return Err(LedgerErrorCode::OrderTerminal);
        }
        if order.pending_amend.is_none() {
            if order.engine_sequence == Some(engine_sequence) && order.engine_id == Some(engine_id)
            {
                return Ok(self.intent_outcome(&order));
            }
            return Err(LedgerErrorCode::NoPendingAmend);
        }
        if let Some(mapped) = self
            .sequence_orders
            .get(&(order.target, engine_sequence))
            .copied()
            && mapped != order_id
            && !self
                .orders
                .get(&mapped)
                .is_some_and(|conflict| conflict.state.is_terminal())
        {
            return Err(LedgerErrorCode::SequenceAlreadyBound);
        }
        self.confirm_amend(order_id, seq)?;
        self.bind_order(order_id, engine_id, engine_sequence, seq)?;
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(LedgerErrorCode::OrderNotFound)?;
        Ok(self.intent_outcome(&order))
    }

    /// Closes the engine-write outbox record after the dispatcher accepted an
    /// amend response without confirming the terms. The ingestor's ordered
    /// `Amended` event remains the normal confirmation path; a pending amend
    /// whose event is missing is reconciled by the dispatcher from the engine
    /// book (`ReconcileAmend`).
    fn ack_amend_dispatch(
        &mut self,
        order_id: OrderId,
        _seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(LedgerErrorCode::OrderNotFound)?;
        if self
            .outbox
            .get(&(order_id, OutboxKind::Amend))
            .is_some_and(|record| record.state == OutboxState::Pending)
        {
            self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
        }
        Ok(self.intent_outcome(&order))
    }

    #[allow(clippy::too_many_arguments)]
    fn settle_fill(
        &mut self,
        event: FillKey,
        taker_order: OrderId,
        maker_order: OrderId,
        price: Fixed,
        volume: Fixed,
        notional: Fixed,
        taker_fee: Fixed,
        taker_fee_asset: AssetId,
        maker_fee: Fixed,
        maker_fee_asset: AssetId,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        self.settle_fill_with_sequences(
            event,
            taker_order,
            maker_order,
            price,
            volume,
            notional,
            taker_fee,
            taker_fee_asset,
            maker_fee,
            maker_fee_asset,
            None,
            seq,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn settle_fill_with_sequences(
        &mut self,
        event: FillKey,
        taker_order: OrderId,
        maker_order: OrderId,
        price: Fixed,
        volume: Fixed,
        notional: Fixed,
        taker_fee: Fixed,
        taker_fee_asset: AssetId,
        maker_fee: Fixed,
        maker_fee_asset: AssetId,
        order_sequences: Option<(u64, u64)>,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        let payload_hash = fill_payload_hash(
            taker_order,
            maker_order,
            price,
            volume,
            notional,
            taker_fee,
            taker_fee_asset,
            maker_fee,
            maker_fee_asset,
        );
        if let Some(existing) = self.seen_fills.get(&event).copied() {
            if existing != payload_hash {
                return Err(LedgerErrorCode::DuplicateEvent);
            }
            let taker = *self
                .orders
                .get(&taker_order)
                .ok_or(LedgerErrorCode::OrderNotFound)?;
            let maker = *self
                .orders
                .get(&maker_order)
                .ok_or(LedgerErrorCode::OrderNotFound)?;
            return Ok(settled_outcome(&taker, &maker));
        }

        positive(price)?;
        positive(volume)?;
        positive(notional)?;
        if Fixed::notional(price, volume) != Some(notional) {
            return Err(LedgerErrorCode::InvalidFill);
        }
        if taker_order == maker_order {
            return Err(LedgerErrorCode::InvalidFill);
        }

        let taker = *self
            .orders
            .get(&taker_order)
            .ok_or(LedgerErrorCode::OrderNotFound)?;
        let maker = *self
            .orders
            .get(&maker_order)
            .ok_or(LedgerErrorCode::OrderNotFound)?;
        if taker.state.is_terminal() || maker.state.is_terminal() {
            return Err(LedgerErrorCode::OrderTerminal);
        }
        let (event_target, engine_id, _, _) = event;
        if taker.target != event_target || maker.target != event_target {
            return Err(LedgerErrorCode::InvalidFill);
        }
        if taker.engine_id.is_some_and(|bound| bound != engine_id)
            || maker.engine_id.is_some_and(|bound| bound != engine_id)
        {
            return Err(LedgerErrorCode::InvalidFill);
        }
        // A fill ordered before an amend confirmation applies against the old
        // terms and volume. `confirm_amend` later adds the pending new open
        // volume to the updated filled volume when the `Amended` event lands.

        let (buyer, seller) = match (taker.side, maker.side) {
            (OrderSide::Buy, OrderSide::Sell) => (taker, maker),
            (OrderSide::Sell, OrderSide::Buy) => (maker, taker),
            _ => return Err(LedgerErrorCode::InvalidFill),
        };
        if buyer.base_asset != seller.base_asset
            || buyer.quote_asset != seller.quote_asset
            || buyer.target != seller.target
        {
            return Err(LedgerErrorCode::InvalidFill);
        }
        let buyer_open = open_volume(&buyer)?;
        let seller_open = open_volume(&seller)?;
        if volume > buyer_open || volume > seller_open {
            return Err(LedgerErrorCode::FillExceedsOrder);
        }

        let (buyer_fee, buyer_fee_asset) = if buyer.id == taker.id {
            (taker_fee, taker_fee_asset)
        } else {
            (maker_fee, maker_fee_asset)
        };
        let (seller_fee, seller_fee_asset) = if seller.id == taker.id {
            (taker_fee, taker_fee_asset)
        } else {
            (maker_fee, maker_fee_asset)
        };
        if buyer_fee != Fixed::ZERO
            && buyer_fee_asset != buyer.base_asset
            && buyer_fee_asset != buyer.quote_asset
        {
            return Err(LedgerErrorCode::InvalidFill);
        }
        if seller_fee != Fixed::ZERO
            && seller_fee_asset != seller.base_asset
            && seller_fee_asset != seller.quote_asset
        {
            return Err(LedgerErrorCode::InvalidFill);
        }
        let buyer_quote_fee = if buyer_fee_asset == buyer.quote_asset {
            buyer_fee
        } else {
            Fixed::ZERO
        };
        let buyer_base_fee = if buyer_fee_asset == buyer.base_asset {
            buyer_fee
        } else {
            Fixed::ZERO
        };
        let seller_quote_fee = if seller_fee_asset == seller.quote_asset {
            seller_fee
        } else {
            Fixed::ZERO
        };
        let seller_base_fee = if seller_fee_asset == seller.base_asset {
            seller_fee
        } else {
            Fixed::ZERO
        };

        let buyer_quote_debit = add_fixed(notional, buyer_quote_fee)?;
        let seller_base_debit = add_fixed(volume, seller_base_fee)?;
        let buyer_base_credit = sub_fixed(volume, buyer_base_fee)?;
        let seller_quote_credit = sub_fixed(notional, seller_quote_fee)?;
        if buyer_quote_debit < Fixed::ZERO
            || seller_base_debit < Fixed::ZERO
            || buyer_base_credit < Fixed::ZERO
            || seller_quote_credit < Fixed::ZERO
        {
            return Err(LedgerErrorCode::InvalidFill);
        }
        if buyer.hold_asset != buyer.quote_asset || seller.hold_asset != seller.base_asset {
            return Err(LedgerErrorCode::InvalidFill);
        }
        let buyer_hold = self
            .holds
            .get(&buyer.hold_id)
            .copied()
            .ok_or(LedgerErrorCode::HoldNotFound)?;
        let seller_hold = self
            .holds
            .get(&seller.hold_id)
            .copied()
            .ok_or(LedgerErrorCode::HoldNotFound)?;
        if buyer_hold.order_id != Some(buyer.id)
            || seller_hold.order_id != Some(seller.id)
            || buyer_hold.user != buyer.user
            || seller_hold.user != seller.user
            || buyer_hold.asset != buyer.quote_asset
            || seller_hold.asset != seller.base_asset
        {
            return Err(LedgerErrorCode::InsufficientHold);
        }
        // A market order has no engine-side spend cap, so a fill can exceed the
        // protection price it was reserved at. The fill has already executed;
        // fund the shortfall from the owner's available balance instead of
        // stalling ingestion. Only an unavailable balance is a hard rejection.
        let buyer_shortfall =
            hold_shortfall(buyer_hold.remaining, buyer.hold_amount, buyer_quote_debit);
        let seller_shortfall =
            hold_shortfall(seller_hold.remaining, seller.hold_amount, seller_base_debit);
        if (buyer_shortfall > Fixed::ZERO
            && self.available(buyer.user, buyer.quote_asset) < buyer_shortfall)
            || (seller_shortfall > Fixed::ZERO
                && self.available(seller.user, seller.base_asset) < seller_shortfall)
        {
            return Err(LedgerErrorCode::InsufficientHold);
        }
        self.fund_hold_shortfall(&buyer, buyer.quote_asset, buyer_shortfall)?;
        self.fund_hold_shortfall(&seller, seller.base_asset, seller_shortfall)?;

        let buyer_owner = self.order_owner(buyer);
        let seller_owner = self.order_owner(seller);
        // Quote leg: buyer held -> seller available + fee account.
        self.post(
            buyer_owner,
            buyer.quote_asset,
            Bucket::Held,
            neg(buyer_quote_debit),
        )?;
        self.post(
            seller_owner,
            seller.quote_asset,
            Bucket::Available,
            seller_quote_credit,
        )?;
        let quote_fee = add_fixed(buyer_quote_fee, seller_quote_fee)?;
        self.post(
            AccountOwner::Fee,
            buyer.quote_asset,
            Bucket::Available,
            quote_fee,
        )?;
        // Base leg: seller held -> buyer available + fee account.
        self.post(
            seller_owner,
            seller.base_asset,
            Bucket::Held,
            neg(seller_base_debit),
        )?;
        self.post(
            buyer_owner,
            buyer.base_asset,
            Bucket::Available,
            buyer_base_credit,
        )?;
        let base_fee = add_fixed(buyer_base_fee, seller_base_fee)?;
        self.post(
            AccountOwner::Fee,
            seller.base_asset,
            Bucket::Available,
            base_fee,
        )?;

        self.consume_hold(buyer.hold_id, buyer_quote_debit)?;
        self.consume_hold(seller.hold_id, seller_base_debit)?;

        let buyer_filled = add_fixed(buyer.filled_volume, volume)?;
        let seller_filled = add_fixed(seller.filled_volume, volume)?;
        let buyer_state = fill_state(buyer_filled, buyer.volume);
        let seller_state = fill_state(seller_filled, seller.volume);
        self.apply_fill_to_order(
            buyer,
            buyer_filled,
            buyer_state,
            buyer_quote_debit,
            engine_id,
            seq,
        )?;
        self.apply_fill_to_order(
            seller,
            seller_filled,
            seller_state,
            seller_base_debit,
            engine_id,
            seq,
        )?;
        if self.grid_strategy_for_order(&buyer).is_some() {
            self.grid_apply_child_fill(&buyer, volume, buyer_fee, buyer_fee_asset, event, seq);
        }
        if self.grid_strategy_for_order(&seller).is_some() {
            self.grid_apply_child_fill(&seller, volume, seller_fee, seller_fee_asset, event, seq);
        }
        if !buyer.state.is_terminal() && buyer_state.is_terminal() {
            self.grid_note_child_terminal(&buyer, buyer.state, buyer_state, seq);
        }
        if !seller.state.is_terminal() && seller_state.is_terminal() {
            self.grid_note_child_terminal(&seller, seller.state, seller_state, seq);
        }

        self.journal_seen_fill(event);
        self.seen_fills.insert(event, payload_hash);
        let taker = *self
            .orders
            .get(&taker_order)
            .ok_or(LedgerErrorCode::OrderNotFound)?;
        let maker = *self
            .orders
            .get(&maker_order)
            .ok_or(LedgerErrorCode::OrderNotFound)?;
        let (taker_sequence, maker_sequence) = order_sequences.unwrap_or_else(|| {
            (
                taker.engine_sequence.unwrap_or(0),
                maker.engine_sequence.unwrap_or(0),
            )
        });
        let time_ms = taker.engine_order.timestamp;
        let event_id = EventId {
            log_index: event.2,
            ordinal: event.3,
        };
        let taker_fill = self.projected_fill_from_orders(
            event.0,
            event.1,
            event_id,
            &taker,
            taker_sequence,
            taker.side,
            false,
            price,
            volume,
            notional,
            taker_fee,
            taker_fee_asset,
            Fixed::ZERO,
            time_ms,
        );
        let maker_fill = self.projected_fill_from_orders(
            event.0,
            event.1,
            event_id,
            &maker,
            maker_sequence,
            maker.side,
            true,
            price,
            volume,
            notional,
            maker_fee,
            maker_fee_asset,
            Fixed::ZERO,
            time_ms,
        );
        self.record_projected_fill(taker_fill);
        self.record_projected_fill(maker_fill);
        Ok(settled_outcome(&taker, &maker))
    }

    fn settle_batch(
        &mut self,
        settlement_id: SettlementId,
        fills: &[FillInstruction],
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        if fills.is_empty() {
            return Err(LedgerErrorCode::EmptyBatch);
        }
        if fills.len() > MAX_SETTLE_BATCH {
            return Err(LedgerErrorCode::BatchTooLarge);
        }
        let payload_hash = settlement_hash(fills);
        if let Some(existing) = self.seen_settlements.get(&settlement_id).copied() {
            if existing != payload_hash {
                return Err(LedgerErrorCode::DuplicateSettlement);
            }
            return Ok(LedgerOutcome::BatchSettled {
                settlement_id,
                applied: 0,
            });
        }

        // Apply in place with an undo journal of touched entries. This keeps
        // atomicity without cloning the order/outbox maps (the old path
        // allocated ~1 GB per page on a 445k-order cell).
        self.begin_batch_undo();
        let result = (|| {
            for fill in fills {
                self.settle_fill(
                    fill.event,
                    fill.taker_order,
                    fill.maker_order,
                    fill.price,
                    fill.volume,
                    fill.notional,
                    fill.taker_fee,
                    fill.taker_fee_asset,
                    fill.maker_fee,
                    fill.maker_fee_asset,
                    seq,
                )?;
            }
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.commit_batch_undo();
                self.seen_settlements.insert(settlement_id, payload_hash);
                self.prune_terminal_orders();
                self.prune_done_outbox();
                Ok(LedgerOutcome::BatchSettled {
                    settlement_id,
                    applied: fills.len() as u32,
                })
            }
            Err(error) => {
                self.rollback_batch_undo();
                Err(error)
            }
        }
    }

    fn apply_engine_events(
        &mut self,
        target: TargetId,
        engine_id: u64,
        events: &[EngineEvent],
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        if events.is_empty() {
            return Err(LedgerErrorCode::EmptyBatch);
        }
        if events.len() > MAX_ENGINE_EVENTS {
            return Err(LedgerErrorCode::BatchTooLarge);
        }
        let cursor_key = (target, engine_id);
        let previous_cursor = self.engine_cursors.get(&cursor_key).copied();
        self.begin_batch_undo();
        let result = (|| {
            let mut applied = 0u32;
            let mut skipped = 0u32;
            let mut cursor = previous_cursor;
            let mut last_in_batch = None;
            for event in events {
                if let Some(last) = last_in_batch
                    && event.event_id <= last
                {
                    return Err(LedgerErrorCode::EventOutOfOrder);
                }
                if let Some(last) = cursor
                    && event.event_id <= last
                {
                    skipped = skipped.saturating_add(1);
                    continue;
                }
                self.apply_engine_event(target, engine_id, event, seq)?;
                applied = applied.saturating_add(1);
                cursor = Some(event.event_id);
                last_in_batch = Some(event.event_id);
            }
            let cursor = cursor.ok_or(LedgerErrorCode::EventOutOfOrder)?;
            Ok((applied, skipped, cursor))
        })();
        match result {
            Ok((applied, skipped, cursor)) => {
                self.commit_batch_undo();
                if applied > 0 {
                    self.engine_cursors.insert(cursor_key, cursor);
                }
                self.prune_terminal_orders();
                self.prune_done_outbox();
                Ok(LedgerOutcome::Ingested {
                    applied,
                    skipped,
                    cursor,
                })
            }
            Err(error) => {
                self.rollback_batch_undo();
                Err(error)
            }
        }
    }

    fn apply_engine_event(
        &mut self,
        target: TargetId,
        engine_id: u64,
        event: &EngineEvent,
        seq: u64,
    ) -> Result<(), LedgerErrorCode> {
        match event.kind {
            EngineEventKind::Fill => {
                let taker_order = self.sequence_order(target, event.order_sequence)?;
                let maker_sequence = event
                    .counterparty_sequence
                    .ok_or(LedgerErrorCode::InvalidFill)?;
                let maker_order = self.sequence_order(target, maker_sequence)?;
                let taker = *self
                    .orders
                    .get(&taker_order)
                    .ok_or(LedgerErrorCode::OrderNotFound)?;
                let maker = *self
                    .orders
                    .get(&maker_order)
                    .ok_or(LedgerErrorCode::OrderNotFound)?;
                if taker.side != event.side {
                    return Err(LedgerErrorCode::InvalidFill);
                }
                let taker_fee_asset = fee_asset(&taker, event.taker_fee_leg);
                let maker_fee_asset = fee_asset(&maker, event.maker_fee_leg);
                self.settle_fill_with_sequences(
                    (
                        target,
                        engine_id,
                        event.event_id.log_index,
                        event.event_id.ordinal,
                    ),
                    taker_order,
                    maker_order,
                    event.price,
                    event.volume,
                    event.notional,
                    event.taker_fee,
                    taker_fee_asset,
                    event.maker_fee,
                    maker_fee_asset,
                    Some((event.order_sequence, maker_sequence)),
                    seq,
                )?;
            }
            EngineEventKind::Rested => {
                let Some(order_id) = self
                    .sequence_orders
                    .get(&(target, event.order_sequence))
                    .copied()
                else {
                    // A lifecycle event for an unbound order carries no
                    // postings; the dispatcher/outbox owns the intent.
                    return Ok(());
                };
                let state = self
                    .orders
                    .get(&order_id)
                    .map(|order| order.state)
                    .ok_or(LedgerErrorCode::OrderNotFound)?;
                if state == OrderState::PendingSubmit || state == OrderState::Unknown {
                    self.journal_order(order_id);
                    if let Some(order) = self.orders.get_mut(&order_id) {
                        order.state = OrderState::Open;
                        order.updated_seq = seq;
                    }
                }
            }
            EngineEventKind::Cancelled => {
                // A legacy/never-bound order has no hold or intent to release.
                // Ignore its terminal event so clearing a pre-intent book does
                // not stall the target.
                if let Some(order_id) = self
                    .sequence_orders
                    .get(&(target, event.order_sequence))
                    .copied()
                {
                    self.finish_order(order_id, OrderState::Cancelled, seq)?;
                }
            }
            EngineEventKind::Triggered => {
                // A stop election has no balance change. An unbound stop is
                // harmless until the dispatcher binds it.
            }
            EngineEventKind::Expired => {
                if let Some(order_id) = self
                    .sequence_orders
                    .get(&(target, event.order_sequence))
                    .copied()
                {
                    self.finish_order(order_id, OrderState::Expired, seq)?;
                }
            }
            EngineEventKind::Rejected => {
                if let Some(order_id) = self
                    .sequence_orders
                    .get(&(target, event.order_sequence))
                    .copied()
                {
                    let order = *self
                        .orders
                        .get(&order_id)
                        .ok_or(LedgerErrorCode::OrderNotFound)?;
                    if order.state.is_terminal() {
                        // A stale cancel/amend rejection after the order
                        // already reached a terminal state has no postings.
                        // The engine can emit it when the inline BFF and the
                        // recovery dispatcher race; retrying the same page
                        // forever would stall the whole target.
                        return Ok(());
                    }
                    if matches!(order.state, OrderState::PendingSubmit | OrderState::Unknown) {
                        self.finish_order(order_id, OrderState::Rejected, seq)?;
                        return Ok(());
                    }
                    // The order was already live, so this rejection belongs
                    // to a refused cancel or amend: the order stays open.
                    if order.cancel_pending {
                        self.journal_order(order_id);
                        if let Some(current) = self.orders.get_mut(&order_id) {
                            current.cancel_pending = false;
                            current.updated_seq = seq;
                        }
                        self.mark_outbox(order_id, OutboxKind::Cancel, OutboxState::Dead);
                    }
                    if order.pending_amend.is_some() {
                        self.reject_amend(order_id, seq)?;
                    }
                }
            }
            EngineEventKind::Amended => {
                let previous_sequence = event.previous_sequence.unwrap_or(event.order_sequence);
                // Direct `ConfirmAmend`/`BindOrder` commands (tests, operator
                // recovery) may have already confirmed and bound the new
                // sequence before the ingestor consumes the replicated event.
                // In that case the previous mapping is already gone; resolve
                // the same intent by its new sequence and apply the event
                // idempotently.
                // An amend for an order the ledger never bound carries no
                // ledger-side postings; like Rested/Cancelled/Expired, ignore
                // it so a legacy engine order cannot stall the whole target.
                // A later fill for an unbound sequence still blocks.
                let order_id = match self.sequence_order(target, previous_sequence) {
                    Ok(order_id) => Some(order_id),
                    Err(LedgerErrorCode::UnknownSequence) => {
                        match self.sequence_order(target, event.order_sequence) {
                            Ok(order_id) => Some(order_id),
                            Err(LedgerErrorCode::UnknownSequence) => None,
                            Err(error) => return Err(error),
                        }
                    }
                    Err(error) => return Err(error),
                };
                let Some(order_id) = order_id else {
                    return Ok(());
                };
                let order = *self
                    .orders
                    .get(&order_id)
                    .ok_or(LedgerErrorCode::OrderNotFound)?;
                if order.state.is_terminal() {
                    // A terminal order cannot be repriced or rebound. Retire a
                    // stale pending amend without reopening the order.
                    if order.pending_amend.is_some() {
                        self.journal_order(order_id);
                        if let Some(current) = self.orders.get_mut(&order_id) {
                            current.pending_amend = None;
                            current.updated_seq = seq;
                        }
                        self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
                    }
                    return Ok(());
                }
                if let Some(pending) = order.pending_amend {
                    // The dispatcher may have confirmed an earlier amend, and
                    // this event can be for that earlier amend while a newer
                    // one is pending. Only the matching event confirms the
                    // pending terms; a non-matching event is stale history.
                    if pending.new_price == event.price && pending.new_volume == event.volume {
                        self.confirm_amend(order_id, seq)?;
                    }
                }
                // The dispatcher closes the outbox record on the engine
                // response but leaves confirmation and the new sequence to this
                // ordered event, so a fill before the amend has already
                // applied against the old terms and sequence.
                if event.order_sequence != previous_sequence
                    && !(self.orders.get(&order_id).is_some_and(|order| {
                        order.engine_sequence == Some(event.order_sequence)
                            && order.engine_id == Some(engine_id)
                    }))
                {
                    self.bind_order(order_id, engine_id, event.order_sequence, seq)?;
                }
            }
        }
        Ok(())
    }

    /// Applies one shard's side of a routed engine page. Every posting is
    /// pre-validated before any state changes; the batch undo journal rolls
    /// back on any rejection so the cursor and postings commit atomically.
    fn apply_postings(
        &mut self,
        target: TargetId,
        engine_id: u64,
        cursor: EventId,
        postings: &[SpotPosting],
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        let cursor_key = (target, engine_id);
        let previous_cursor = self.engine_cursors.get(&cursor_key).copied();
        // A router retry replays every shard command of the page, including
        // earlier non-empty posting batches whose cursor is behind the shard's
        // page-boundary cursor. Only a batch that would advance postings past
        // the stored cursor while claiming an older page boundary is out of
        // order; pure replays are skipped below and keep the cursor monotonic.
        if let Some(previous) = previous_cursor
            && cursor < previous
            && postings.iter().any(|posting| posting.event_id > previous)
        {
            return Err(LedgerErrorCode::EventOutOfOrder);
        }
        let mut seen_in_page = FxHashSet::default();
        let mut last_order = None;
        for posting in postings {
            let key = (
                target,
                engine_id,
                posting.event_id.log_index,
                posting.event_id.ordinal,
            );
            if previous_cursor.is_some_and(|previous| posting.event_id <= previous) {
                continue;
            }
            if let Some(last) = last_order
                && posting.event_id <= last
            {
                return Err(LedgerErrorCode::EventOutOfOrder);
            }
            last_order = Some(posting.event_id);
            if !seen_in_page.insert(key) {
                return Err(LedgerErrorCode::DuplicateEvent);
            }
            if let Some(existing) = self.seen_fills.get(&key).copied() {
                if posting.kind == EngineEventKind::Fill && existing != posting_fill_hash(posting) {
                    return Err(LedgerErrorCode::DuplicateEvent);
                }
                continue;
            }
            if posting.kind != EngineEventKind::Fill {
                continue;
            }
            let order_id = self
                .sequence_orders
                .get(&(target, posting.order_sequence))
                .copied()
                .ok_or(LedgerErrorCode::UnknownSequence)?;
            let order = self
                .orders
                .get(&order_id)
                .ok_or(LedgerErrorCode::OrderNotFound)?;
            let expected_side = match posting.role {
                PostingRole::Taker => posting.side,
                PostingRole::Maker => posting.side.opposite(),
            };
            if order.side != expected_side
                || order.target != target
                || order.engine_id.is_some_and(|bound| bound != engine_id)
                || order.state.is_terminal()
                || posting.price <= Fixed::ZERO
                || posting.volume <= Fixed::ZERO
                || posting.notional <= Fixed::ZERO
                || Fixed::notional(posting.price, posting.volume) != Some(posting.notional)
                || posting.volume > open_volume(order)?
            {
                return Err(LedgerErrorCode::InvalidFill);
            }
            if posting.fee != Fixed::ZERO
                && fee_asset(order, posting.fee_leg) != order.base_asset
                && fee_asset(order, posting.fee_leg) != order.quote_asset
            {
                return Err(LedgerErrorCode::InvalidFill);
            }
        }

        self.begin_batch_undo();
        let result = (|| {
            let mut applied = 0u32;
            let mut skipped = 0u32;
            let mut last = previous_cursor;
            for posting in postings {
                let key = (
                    target,
                    engine_id,
                    posting.event_id.log_index,
                    posting.event_id.ordinal,
                );
                if last.is_some_and(|cursor| posting.event_id <= cursor) {
                    skipped = skipped.saturating_add(1);
                    continue;
                }
                if let Some(existing) = self.seen_fills.get(&key).copied() {
                    if posting.kind == EngineEventKind::Fill
                        && existing != posting_fill_hash(posting)
                    {
                        return Err(LedgerErrorCode::DuplicateEvent);
                    }
                    skipped = skipped.saturating_add(1);
                    last = Some(posting.event_id);
                    continue;
                }
                self.apply_spot_posting(target, engine_id, posting, seq)?;
                applied = applied.saturating_add(1);
                last = Some(posting.event_id);
            }
            let final_cursor = last.map_or(cursor, |last| last.max(cursor));
            Ok((applied, skipped, final_cursor))
        })();
        match result {
            Ok((applied, skipped, cursor)) => {
                self.commit_batch_undo();
                self.engine_cursors.insert(cursor_key, cursor);
                self.prune_terminal_orders();
                self.prune_done_outbox();
                Ok(LedgerOutcome::PostingsIngested {
                    applied,
                    skipped,
                    cursor,
                })
            }
            Err(error) => {
                self.rollback_batch_undo();
                Err(error)
            }
        }
    }

    fn apply_spot_posting(
        &mut self,
        target: TargetId,
        engine_id: u64,
        posting: &SpotPosting,
        seq: u64,
    ) -> Result<(), LedgerErrorCode> {
        let key = (
            target,
            engine_id,
            posting.event_id.log_index,
            posting.event_id.ordinal,
        );
        match posting.kind {
            EngineEventKind::Fill => {
                let order_id = self.sequence_order(target, posting.order_sequence)?;
                let order = *self
                    .orders
                    .get(&order_id)
                    .ok_or(LedgerErrorCode::OrderNotFound)?;
                let expected_side = match posting.role {
                    PostingRole::Taker => posting.side,
                    PostingRole::Maker => posting.side.opposite(),
                };
                if order.side != expected_side
                    || order.target != target
                    || order.engine_id.is_some_and(|bound| bound != engine_id)
                    || order.state.is_terminal()
                    || posting.price <= Fixed::ZERO
                    || posting.volume <= Fixed::ZERO
                    || posting.notional <= Fixed::ZERO
                    || Fixed::notional(posting.price, posting.volume) != Some(posting.notional)
                    || posting.volume > open_volume(&order)?
                {
                    return Err(LedgerErrorCode::InvalidFill);
                }
                let (
                    debit_asset,
                    quote_fee,
                    base_fee,
                    quote_debit,
                    base_credit,
                    quote_credit,
                    base_debit,
                ) = match order.side {
                    OrderSide::Buy => {
                        let quote_fee = if posting.fee_leg == FeeLeg::Quote {
                            posting.fee
                        } else {
                            Fixed::ZERO
                        };
                        let base_fee = if posting.fee_leg == FeeLeg::Base {
                            posting.fee
                        } else {
                            Fixed::ZERO
                        };
                        let quote_debit = add_fixed(posting.notional, quote_fee)?;
                        let base_credit = sub_fixed(posting.volume, base_fee)?;
                        if quote_debit < Fixed::ZERO || base_credit < Fixed::ZERO {
                            return Err(LedgerErrorCode::InvalidFill);
                        }
                        (
                            order.quote_asset,
                            quote_fee,
                            base_fee,
                            quote_debit,
                            base_credit,
                            Fixed::ZERO,
                            Fixed::ZERO,
                        )
                    }
                    OrderSide::Sell => {
                        let base_fee = if posting.fee_leg == FeeLeg::Base {
                            posting.fee
                        } else {
                            Fixed::ZERO
                        };
                        let quote_fee = if posting.fee_leg == FeeLeg::Quote {
                            posting.fee
                        } else {
                            Fixed::ZERO
                        };
                        let base_debit = add_fixed(posting.volume, base_fee)?;
                        let quote_credit = sub_fixed(posting.notional, quote_fee)?;
                        if base_debit < Fixed::ZERO || quote_credit < Fixed::ZERO {
                            return Err(LedgerErrorCode::InvalidFill);
                        }
                        (
                            order.base_asset,
                            quote_fee,
                            base_fee,
                            Fixed::ZERO,
                            Fixed::ZERO,
                            quote_credit,
                            base_debit,
                        )
                    }
                };
                let debit = match order.side {
                    OrderSide::Buy => quote_debit,
                    OrderSide::Sell => base_debit,
                };
                let expected_hold = match order.side {
                    OrderSide::Buy => order.quote_asset,
                    OrderSide::Sell => order.base_asset,
                };
                if order.hold_asset != expected_hold {
                    return Err(LedgerErrorCode::InvalidFill);
                }
                let hold = self
                    .holds
                    .get(&order.hold_id)
                    .copied()
                    .ok_or(LedgerErrorCode::HoldNotFound)?;
                if hold.order_id != Some(order.id)
                    || hold.user != order.user
                    || hold.asset != expected_hold
                {
                    return Err(LedgerErrorCode::InsufficientHold);
                }
                let shortfall = hold_shortfall(hold.remaining, order.hold_amount, debit);
                if shortfall > Fixed::ZERO && self.available(order.user, debit_asset) < shortfall {
                    return Err(LedgerErrorCode::InsufficientHold);
                }
                self.fund_hold_shortfall(&order, debit_asset, shortfall)?;
                match order.side {
                    OrderSide::Buy => {
                        self.post(
                            self.order_owner(order),
                            order.quote_asset,
                            Bucket::Held,
                            neg(quote_debit),
                        )?;
                        self.post(
                            AccountOwner::Fee,
                            order.quote_asset,
                            Bucket::Available,
                            quote_fee,
                        )?;
                        self.post(
                            AccountOwner::Clearing,
                            order.quote_asset,
                            Bucket::Available,
                            posting.notional,
                        )?;
                        self.post(
                            AccountOwner::Clearing,
                            order.base_asset,
                            Bucket::Available,
                            neg(posting.volume),
                        )?;
                        self.post(
                            self.order_owner(order),
                            order.base_asset,
                            Bucket::Available,
                            base_credit,
                        )?;
                        self.post(
                            AccountOwner::Fee,
                            order.base_asset,
                            Bucket::Available,
                            base_fee,
                        )?;
                    }
                    OrderSide::Sell => {
                        self.post(
                            self.order_owner(order),
                            order.base_asset,
                            Bucket::Held,
                            neg(base_debit),
                        )?;
                        self.post(
                            AccountOwner::Fee,
                            order.base_asset,
                            Bucket::Available,
                            base_fee,
                        )?;
                        self.post(
                            AccountOwner::Clearing,
                            order.base_asset,
                            Bucket::Available,
                            posting.volume,
                        )?;
                        self.post(
                            AccountOwner::Clearing,
                            order.quote_asset,
                            Bucket::Available,
                            neg(posting.notional),
                        )?;
                        self.post(
                            self.order_owner(order),
                            order.quote_asset,
                            Bucket::Available,
                            quote_credit,
                        )?;
                        self.post(
                            AccountOwner::Fee,
                            order.quote_asset,
                            Bucket::Available,
                            quote_fee,
                        )?;
                    }
                }
                self.consume_hold(order.hold_id, debit)?;
                let filled = add_fixed(order.filled_volume, posting.volume)?;
                let state = fill_state(filled, order.volume);
                self.apply_fill_to_order(order, filled, state, debit, engine_id, seq)?;
                let updated_order = self.orders.get(&order_id).copied().unwrap_or(order);
                if self.grid_strategy_for_order(&updated_order).is_some() {
                    let charged_asset = fee_asset(&updated_order, posting.fee_leg);
                    let charged_fee = if posting.fee_leg == FeeLeg::Base
                        && charged_asset == updated_order.base_asset
                        || posting.fee_leg == FeeLeg::Quote
                            && charged_asset == updated_order.quote_asset
                    {
                        posting.fee
                    } else {
                        Fixed::ZERO
                    };
                    self.grid_apply_child_fill(
                        &updated_order,
                        posting.volume,
                        charged_fee,
                        charged_asset,
                        key,
                        seq,
                    );
                }
                if !order.state.is_terminal() && state.is_terminal() {
                    self.grid_note_child_terminal(&order, order.state, state, seq);
                }
                let projected = self.projected_fill_from_orders(
                    target,
                    engine_id,
                    posting.event_id,
                    &updated_order,
                    posting.order_sequence,
                    updated_order.side,
                    matches!(posting.role, PostingRole::Maker),
                    posting.price,
                    posting.volume,
                    posting.notional,
                    posting.fee,
                    fee_asset(&updated_order, posting.fee_leg),
                    Fixed::ZERO,
                    updated_order.engine_order.timestamp,
                );
                self.record_projected_fill(projected);
                self.journal_seen_fill(key);
                self.seen_fills.insert(key, posting_fill_hash(posting));
            }
            EngineEventKind::Rested => {
                if let Some(order_id) = self
                    .sequence_orders
                    .get(&(target, posting.order_sequence))
                    .copied()
                {
                    let state = self
                        .orders
                        .get(&order_id)
                        .map(|order| order.state)
                        .ok_or(LedgerErrorCode::OrderNotFound)?;
                    if matches!(state, OrderState::PendingSubmit | OrderState::Unknown) {
                        self.journal_order(order_id);
                        if let Some(order) = self.orders.get_mut(&order_id) {
                            order.state = OrderState::Open;
                            order.updated_seq = seq;
                        }
                    }
                }
            }
            EngineEventKind::Cancelled => {
                if let Some(order_id) = self
                    .sequence_orders
                    .get(&(target, posting.order_sequence))
                    .copied()
                {
                    self.finish_order(order_id, OrderState::Cancelled, seq)?;
                }
            }
            EngineEventKind::Expired => {
                if let Some(order_id) = self
                    .sequence_orders
                    .get(&(target, posting.order_sequence))
                    .copied()
                {
                    self.finish_order(order_id, OrderState::Expired, seq)?;
                }
            }
            EngineEventKind::Triggered => {}
            EngineEventKind::Rejected => {
                if let Some(order_id) = self
                    .sequence_orders
                    .get(&(target, posting.order_sequence))
                    .copied()
                {
                    let order = *self
                        .orders
                        .get(&order_id)
                        .ok_or(LedgerErrorCode::OrderNotFound)?;
                    if order.state.is_terminal() {
                        return Ok(());
                    }
                    if matches!(order.state, OrderState::PendingSubmit | OrderState::Unknown) {
                        self.finish_order(order_id, OrderState::Rejected, seq)?;
                        return Ok(());
                    }
                    if order.cancel_pending {
                        self.journal_order(order_id);
                        if let Some(current) = self.orders.get_mut(&order_id) {
                            current.cancel_pending = false;
                            current.updated_seq = seq;
                        }
                        self.mark_outbox(order_id, OutboxKind::Cancel, OutboxState::Dead);
                    }
                    if order.pending_amend.is_some() {
                        self.reject_amend(order_id, seq)?;
                    }
                }
            }
            EngineEventKind::Amended => {
                let previous_sequence = posting.previous_sequence.unwrap_or(posting.order_sequence);
                let order_id = match self.sequence_order(target, previous_sequence) {
                    Ok(order_id) => Some(order_id),
                    Err(LedgerErrorCode::UnknownSequence) => {
                        match self.sequence_order(target, posting.order_sequence) {
                            Ok(order_id) => Some(order_id),
                            Err(LedgerErrorCode::UnknownSequence) => None,
                            Err(error) => return Err(error),
                        }
                    }
                    Err(error) => return Err(error),
                };
                let Some(order_id) = order_id else {
                    return Ok(());
                };
                let order = *self
                    .orders
                    .get(&order_id)
                    .ok_or(LedgerErrorCode::OrderNotFound)?;
                if order.state.is_terminal() {
                    if order.pending_amend.is_some() {
                        self.journal_order(order_id);
                        if let Some(current) = self.orders.get_mut(&order_id) {
                            current.pending_amend = None;
                            current.updated_seq = seq;
                        }
                        self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
                    }
                    return Ok(());
                }
                if let Some(pending) = order.pending_amend
                    && pending.new_price == posting.price
                    && pending.new_volume == posting.volume
                {
                    self.confirm_amend(order_id, seq)?;
                }
                if posting.order_sequence != previous_sequence
                    && !(self.orders.get(&order_id).is_some_and(|order| {
                        order.engine_sequence == Some(posting.order_sequence)
                            && order.engine_id == Some(engine_id)
                    }))
                {
                    self.bind_order(order_id, engine_id, posting.order_sequence, seq)?;
                }
            }
        }
        Ok(())
    }

    fn sequence_order(&self, target: TargetId, sequence: u64) -> Result<OrderId, LedgerErrorCode> {
        self.sequence_orders
            .get(&(target, sequence))
            .copied()
            .ok_or(LedgerErrorCode::UnknownSequence)
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_fill_to_order(
        &mut self,
        order: OrderIntent,
        filled: Fixed,
        state: OrderState,
        debit: Fixed,
        engine_id: u64,
        seq: u64,
    ) -> Result<(), LedgerErrorCode> {
        let terminal = state.is_terminal();
        self.journal_order(order.id);
        {
            let Some(current) = self.orders.get_mut(&order.id) else {
                return Err(LedgerErrorCode::OrderNotFound);
            };
            current.filled_volume = filled;
            current.state = state;
            current.hold_amount = sub_fixed(current.hold_amount, debit)?;
            current.updated_seq = seq;
            if current.engine_id.is_none() {
                // A fill proves the order reached an engine.
                current.engine_id = Some(engine_id);
            }
            if terminal {
                current.cancel_pending = false;
                current.pending_amend = None;
                current.hold_amount = Fixed::ZERO;
            }
        }
        if terminal {
            if let Some(updated) = self.orders.get(&order.id).copied() {
                self.note_terminal_order(&updated);
            }
            self.mark_outbox(order.id, OutboxKind::Submit, OutboxState::Done);
            self.mark_outbox(order.id, OutboxKind::Cancel, OutboxState::Dead);
            self.mark_outbox(order.id, OutboxKind::Amend, OutboxState::Dead);
            self.release_order_hold(order.hold_id)?;
        }
        Ok(())
    }

    /// Moves `shortfall` from the owner's available balance into the order
    /// hold so a fill that exceeds its reservation can still settle. The order
    /// and hold amounts move together, keeping `validate()`'s invariant.
    fn fund_hold_shortfall(
        &mut self,
        order: &OrderIntent,
        asset: AssetId,
        shortfall: Fixed,
    ) -> Result<(), LedgerErrorCode> {
        if shortfall == Fixed::ZERO {
            return Ok(());
        }
        if shortfall < Fixed::ZERO {
            return Err(LedgerErrorCode::InvalidAmount);
        }
        let hold = self
            .holds
            .get(&order.hold_id)
            .copied()
            .ok_or(LedgerErrorCode::HoldNotFound)?;
        let current = *self
            .orders
            .get(&order.id)
            .ok_or(LedgerErrorCode::OrderNotFound)?;
        let remaining = add_fixed(hold.remaining, shortfall)?;
        let hold_amount = add_fixed(current.hold_amount, shortfall)?;
        self.journal_hold(order.hold_id);
        self.journal_order(order.id);
        self.post(
            self.order_owner(order),
            asset,
            Bucket::Available,
            neg(shortfall),
        )?;
        self.post(self.order_owner(order), asset, Bucket::Held, shortfall)?;
        if let Some(entry) = self.holds.get_mut(&order.hold_id) {
            entry.remaining = remaining;
        }
        if let Some(entry) = self.orders.get_mut(&order.id) {
            entry.hold_amount = hold_amount;
        }
        Ok(())
    }

    fn consume_hold(&mut self, hold_id: HoldId, amount: Fixed) -> Result<(), LedgerErrorCode> {
        if amount < Fixed::ZERO {
            return Err(LedgerErrorCode::InvalidAmount);
        }
        if amount == Fixed::ZERO {
            return Ok(());
        }
        let hold = self
            .holds
            .get(&hold_id)
            .copied()
            .ok_or(LedgerErrorCode::HoldNotFound)?;
        self.journal_hold(hold_id);
        let remaining = sub_fixed(hold.remaining, amount)?;
        if remaining < Fixed::ZERO {
            return Err(LedgerErrorCode::InsufficientHold);
        }
        if remaining == Fixed::ZERO {
            self.holds.remove(&hold_id);
        } else if let Some(entry) = self.holds.get_mut(&hold_id) {
            entry.remaining = remaining;
        }
        Ok(())
    }

    fn finish_order(
        &mut self,
        order_id: OrderId,
        state: OrderState,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(LedgerErrorCode::OrderNotFound)?;
        if order.state.is_terminal() {
            if order.state == state {
                return Ok(self.intent_outcome(&order));
            }
            return Err(LedgerErrorCode::OrderTerminal);
        }
        self.journal_order(order_id);
        self.release_order_hold(order.hold_id)?;
        let updated = {
            let Some(current) = self.orders.get_mut(&order_id) else {
                return Err(LedgerErrorCode::OrderNotFound);
            };
            current.state = state;
            current.cancel_pending = false;
            current.pending_amend = None;
            current.hold_amount = Fixed::ZERO;
            current.updated_seq = seq;
            *current
        };
        let outcome = self.intent_outcome(&updated);
        self.note_terminal_order(&updated);
        self.mark_outbox(order_id, OutboxKind::Submit, OutboxState::Done);
        if state == OrderState::Cancelled || state == OrderState::Expired {
            self.mark_outbox(order_id, OutboxKind::Cancel, OutboxState::Done);
        } else {
            // A rejected/filled order can no longer honor a queued cancel.
            self.mark_outbox(order_id, OutboxKind::Cancel, OutboxState::Dead);
        }
        self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Dead);
        self.grid_note_child_terminal(&order, order.state, state, seq);
        Ok(outcome)
    }

    /// Records a terminal transition in the retention index and prunes when
    /// the retained terminal set exceeds the cap by one slack batch.
    fn note_terminal_order(&mut self, order: &OrderIntent) {
        if !order.state.is_terminal() {
            return;
        }
        self.journal_terminal((order.updated_seq, order.id));
        self.terminal_orders.insert((order.updated_seq, order.id));
        if self.journal.is_none()
            && self.terminal_orders.len() > MAX_TERMINAL_ORDERS + TERMINAL_PRUNE_SLACK
        {
            self.prune_terminal_orders();
        }
    }

    fn prune_terminal_orders(&mut self) {
        self.prune_terminal_orders_to(MAX_TERMINAL_ORDERS);
    }

    /// Removes the oldest terminal orders until at most `limit` remain. Open,
    /// partially filled and unknown orders are never touched. The client key
    /// and sequence binding are dropped with the order, so a retry after the
    /// retention window can create a new intent; the engine's own
    /// client-order-id window is the same kind of bounded contract.
    fn prune_terminal_orders_to(&mut self, limit: usize) {
        if self.terminal_orders.len() <= limit {
            return;
        }
        let remove = self.terminal_orders.len() - limit;
        let victims: Vec<(u64, OrderId)> =
            self.terminal_orders.iter().take(remove).copied().collect();
        for (seq, order_id) in victims {
            self.terminal_orders.remove(&(seq, order_id));
            if let Some(intent) = self.orders.get(&order_id).copied()
                && let Some(touched) = self.projection_touched.as_mut()
            {
                touched.removed_orders.insert(
                    order_id,
                    ProjectedOrder {
                        intent,
                        client_order_id: self.client_order_ids.get(&order_id).cloned(),
                    },
                );
            }
            self.journal_order(order_id);
            let Some(order) = self.orders.remove(&order_id) else {
                continue;
            };
            let client_key = (order.user, order.target, order.client_key);
            if self.client_orders.get(&client_key) == Some(&order_id) {
                self.client_orders.remove(&client_key);
            }
            if let Some(engine_sequence) = order.engine_sequence
                && self.sequence_orders.get(&(order.target, engine_sequence)) == Some(&order_id)
            {
                self.sequence_orders
                    .remove(&(order.target, engine_sequence));
            }
            for kind in [OutboxKind::Submit, OutboxKind::Cancel, OutboxKind::Amend] {
                self.journal_outbox((order_id, kind));
                self.outbox.remove(&(order_id, kind));
                self.outbox_leases.remove(&(order_id, kind));
                self.outbox_traffic_class.remove(&(order_id, kind));
            }
            self.journal_client_order_id(order_id);
            self.client_order_ids.remove(&order_id);
            self.terminal_watermark = self.terminal_watermark.max(order.updated_seq);
        }
    }

    fn release_order_hold(&mut self, hold_id: HoldId) -> Result<(), LedgerErrorCode> {
        let Some(hold) = self.holds.get(&hold_id).copied() else {
            return Ok(());
        };
        self.journal_hold(hold_id);
        self.holds.remove(&hold_id);
        if hold.remaining > Fixed::ZERO {
            self.post(
                self.hold_owner(hold_id, hold.user),
                hold.asset,
                Bucket::Held,
                neg(hold.remaining),
            )?;
            self.post(
                self.hold_owner(hold_id, hold.user),
                hold.asset,
                Bucket::Available,
                hold.remaining,
            )?;
        }
        Ok(())
    }

    fn release_hold_amount(
        &mut self,
        hold_id: HoldId,
        amount: Fixed,
    ) -> Result<(), LedgerErrorCode> {
        positive(amount)?;
        let hold = self
            .holds
            .get(&hold_id)
            .copied()
            .ok_or(LedgerErrorCode::HoldNotFound)?;
        self.journal_hold(hold_id);
        if hold.remaining < amount {
            return Err(LedgerErrorCode::InsufficientHold);
        }
        self.post(
            self.hold_owner(hold_id, hold.user),
            hold.asset,
            Bucket::Held,
            neg(amount),
        )?;
        self.post(
            self.hold_owner(hold_id, hold.user),
            hold.asset,
            Bucket::Available,
            amount,
        )?;
        let remaining = hold
            .remaining
            .checked_sub(amount)
            .ok_or(LedgerErrorCode::InsufficientHold)?;
        if remaining == Fixed::ZERO {
            self.holds.remove(&hold_id);
        } else if let Some(entry) = self.holds.get_mut(&hold_id) {
            entry.remaining = remaining;
        }
        Ok(())
    }

    fn mark_outbox(&mut self, order_id: OrderId, kind: OutboxKind, state: OutboxState) {
        self.journal_outbox((order_id, kind));
        if let Some(record) = self.outbox.get_mut(&(order_id, kind)) {
            record.state = state;
        }
        if state != OutboxState::Pending {
            self.outbox_leases.remove(&(order_id, kind));
            self.outbox_traffic_class.remove(&(order_id, kind));
        }
        if state == OutboxState::Done && self.journal.is_none() {
            self.prune_done_outbox();
        }
    }

    /// Keep a bounded terminal-outbox history for the console. Pending/Dead
    /// records are never pruned; the hot-path clone and snapshot shrink with
    /// the number of completed submits/cancels/amends.
    fn prune_done_outbox(&mut self) {
        if self.outbox.len() <= MAX_DONE_OUTBOX * 2 {
            return;
        }
        let mut done: Vec<(u64, (OrderId, OutboxKind))> = self
            .outbox
            .iter()
            .filter(|(_, record)| record.state == OutboxState::Done)
            .map(|(key, record)| (record.seq, *key))
            .collect();
        if done.len() <= MAX_DONE_OUTBOX {
            return;
        }
        done.sort_unstable_by_key(|(seq, _)| *seq);
        let remove = done.len() - MAX_DONE_OUTBOX;
        for (_, key) in done.into_iter().take(remove) {
            self.journal_outbox(key);
            self.outbox.remove(&key);
        }
    }

    fn intent_outcome(&self, order: &OrderIntent) -> LedgerOutcome {
        LedgerOutcome::Intent {
            order_id: order.id,
            hold_id: order.hold_id,
            state: order.state,
            available: self.available(order.user, order.hold_asset),
            held: self.held(order.user, order.hold_asset),
        }
    }

    /// Keep the usual withdrawal reference plus a payload-bound decision in
    /// the replicated external-reference set. Legacy Withdraw entries only
    /// recorded the attempt, including when the debit was rejected.
    fn bridge_withdraw(
        &mut self,
        user: UserId,
        asset: AssetId,
        amount: Fixed,
        external_ref: ExternalRef,
    ) -> Result<(UserId, AssetId), LedgerErrorCode> {
        const APPLIED: u8 = 2;
        const INSUFFICIENT: u8 = 3;
        let mut hasher = blake3::Hasher::new();
        hasher.update(&external_ref.to_le_bytes());
        hasher.update(&user.to_le_bytes());
        hasher.update(&asset.to_le_bytes());
        hasher.update(&amount.raw().to_le_bytes());
        let key = u128::from_le_bytes(hasher.finalize().as_bytes()[..16].try_into().unwrap());

        if self.seen_external.contains(&(APPLIED, key)) {
            return Ok((user, asset));
        }
        if self.seen_external.contains(&(INSUFFICIENT, key)) {
            return Err(LedgerErrorCode::InsufficientFunds);
        }
        // The ordinary Withdraw path guards against a second debit for the
        // same reference, including a conflicting payload or legacy attempt.
        let result = self.apply_simple(&LedgerCommand::Withdraw {
            user,
            asset,
            amount,
            external_ref,
        });
        match result {
            Ok(_) => self.seen_external.insert((APPLIED, key)),
            Err(LedgerErrorCode::InsufficientFunds) => {
                self.seen_external.insert((INSUFFICIENT, key))
            }
            _ => return result,
        };
        result
    }

    fn apply_simple(
        &mut self,
        command: &LedgerCommand,
    ) -> Result<(UserId, AssetId), LedgerErrorCode> {
        match command {
            LedgerCommand::Noop => Ok((0, 0)),
            LedgerCommand::BridgeWithdraw {
                user,
                asset,
                amount,
                external_ref,
            } => self.bridge_withdraw(*user, *asset, *amount, *external_ref),
            LedgerCommand::Deposit {
                user,
                asset,
                amount,
                external_ref,
            } => {
                positive(*amount)?;
                if !self.seen_external.insert((0, *external_ref)) {
                    return Err(LedgerErrorCode::DuplicateExternalRef);
                }
                self.post(
                    AccountOwner::External,
                    *asset,
                    Bucket::Available,
                    neg(*amount),
                )?;
                self.post(
                    AccountOwner::User(*user),
                    *asset,
                    Bucket::Available,
                    *amount,
                )?;
                Ok((*user, *asset))
            }
            LedgerCommand::Withdraw {
                user,
                asset,
                amount,
                external_ref,
            } => {
                positive(*amount)?;
                if !self.seen_external.insert((1, *external_ref)) {
                    return Err(LedgerErrorCode::DuplicateExternalRef);
                }
                let available = self.available(*user, *asset);
                if available < *amount {
                    return Err(LedgerErrorCode::InsufficientFunds);
                }
                self.post(
                    AccountOwner::User(*user),
                    *asset,
                    Bucket::Available,
                    neg(*amount),
                )?;
                self.post(AccountOwner::External, *asset, Bucket::Available, *amount)?;
                Ok((*user, *asset))
            }
            LedgerCommand::Reserve {
                hold_id,
                user,
                asset,
                amount,
            } => {
                positive(*amount)?;
                if self.holds.contains_key(hold_id) {
                    return Err(LedgerErrorCode::HoldAlreadyExists);
                }
                let available = self.available(*user, *asset);
                if available < *amount {
                    return Err(LedgerErrorCode::InsufficientFunds);
                }
                self.post(
                    AccountOwner::User(*user),
                    *asset,
                    Bucket::Available,
                    neg(*amount),
                )?;
                self.post(AccountOwner::User(*user), *asset, Bucket::Held, *amount)?;
                self.journal_hold(*hold_id);
                self.holds.insert(
                    *hold_id,
                    Hold {
                        id: *hold_id,
                        user: *user,
                        asset: *asset,
                        remaining: *amount,
                        order_id: None,
                    },
                );
                Ok((*user, *asset))
            }
            LedgerCommand::Release { hold_id, amount } => {
                positive(*amount)?;
                let hold = self
                    .holds
                    .get(hold_id)
                    .copied()
                    .ok_or(LedgerErrorCode::HoldNotFound)?;
                if hold.order_id.is_some() {
                    return Err(LedgerErrorCode::InvalidState);
                }
                self.release_hold_amount(*hold_id, *amount)?;
                Ok((hold.user, hold.asset))
            }
            LedgerCommand::Transfer {
                from,
                to,
                asset,
                amount,
            } => {
                positive(*amount)?;
                if from == to {
                    return Err(LedgerErrorCode::SameAccount);
                }
                let available = self.available(*from, *asset);
                if available < *amount {
                    return Err(LedgerErrorCode::InsufficientFunds);
                }
                self.post(
                    AccountOwner::User(*from),
                    *asset,
                    Bucket::Available,
                    neg(*amount),
                )?;
                self.post(AccountOwner::User(*to), *asset, Bucket::Available, *amount)?;
                Ok((*from, *asset))
            }
            _ => Err(LedgerErrorCode::InvalidState),
        }
    }

    fn post(
        &mut self,
        owner: AccountOwner,
        asset: AssetId,
        bucket: Bucket,
        delta: Fixed,
    ) -> Result<(), LedgerErrorCode> {
        let key = AccountKey {
            owner,
            asset,
            bucket,
        };
        self.journal_account(key);
        let current = self.accounts.get(&key).copied().unwrap_or(Fixed::ZERO);
        let raw = current
            .raw()
            .checked_add(delta.raw())
            .ok_or(LedgerErrorCode::InvalidAmount)?;
        if raw == 0 {
            self.accounts.remove(&key);
        } else {
            self.accounts.insert(key, Fixed::from_raw(raw));
        }
        Ok(())
    }

    /// Structural checks used after recovery and by tests.
    pub fn validate(&self) -> Result<(), String> {
        let mut totals: BTreeMap<AssetId, i128> = BTreeMap::new();
        for (key, amount) in &self.accounts {
            *totals.entry(key.asset).or_default() += amount.raw();
            if matches!(
                key.owner,
                AccountOwner::User(_) | AccountOwner::Strategy { .. }
            ) && amount.raw() < 0
            {
                return Err(format!("negative user balance: {key:?}"));
            }
        }
        for (asset, total) in totals {
            if total != 0 {
                return Err(format!("asset {asset} does not sum to zero: {total}"));
            }
        }

        let mut held: BTreeMap<(UserId, AssetId), i128> = BTreeMap::new();
        let mut strategy_held: BTreeMap<(UserId, u64, AssetId), i128> = BTreeMap::new();
        for hold in self.holds.values() {
            if hold.remaining.raw() <= 0 {
                return Err(format!("non-positive hold: {}", hold.id));
            }
            if let Some(strategy_id) = self.strategy_holds.get(&hold.id) {
                *strategy_held
                    .entry((hold.user, *strategy_id, hold.asset))
                    .or_default() += hold.remaining.raw();
            } else {
                *held.entry((hold.user, hold.asset)).or_default() += hold.remaining.raw();
            }
        }
        for ((user, asset), expected) in held {
            let actual = self.held(user, asset).raw();
            if actual != expected {
                return Err(format!(
                    "holds for user {user} asset {asset} sum to {expected}, bucket holds {actual}"
                ));
            }
        }
        for ((user, strategy_id, asset), expected) in strategy_held {
            let key = AccountKey {
                owner: AccountOwner::Strategy { user, strategy_id },
                asset,
                bucket: Bucket::Held,
            };
            let actual = self
                .accounts
                .get(&key)
                .copied()
                .unwrap_or(Fixed::ZERO)
                .raw();
            if actual != expected {
                return Err(format!(
                    "strategy {strategy_id} holds for user {user} asset {asset} sum to {expected}, bucket holds {actual}"
                ));
            }
        }

        for (order_id, client_order_id) in &self.client_order_ids {
            if !self.orders.contains_key(order_id) {
                return Err(format!(
                    "client order id mapping for missing order {order_id}"
                ));
            }
            // Native placement currently accepts client order ids longer
            // than the documented 128-byte engine bound (known gap). Keep the
            // stored mapping recoverable; only an empty value indicates a
            // corrupted snapshot entry.
            if client_order_id.is_empty() {
                return Err(format!("invalid client order id for order {order_id}"));
            }
        }
        for order in self.orders.values() {
            if self
                .client_orders
                .get(&(order.user, order.target, order.client_key))
                != Some(&order.id)
            {
                return Err(format!("missing client-key index for order {}", order.id));
            }
            if order.state.is_terminal() {
                if self.holds.contains_key(&order.hold_id) {
                    return Err(format!("terminal order {} still has a hold", order.id));
                }
                continue;
            }
            let hold = self
                .holds
                .get(&order.hold_id)
                .ok_or_else(|| format!("active order {} has no hold", order.id))?;
            if hold.order_id != Some(order.id)
                || hold.user != order.user
                || hold.asset != order.hold_asset
            {
                return Err(format!("order {} hold does not match", order.id));
            }
            if hold.remaining != order.hold_amount {
                return Err(format!("order {} hold amount mismatch", order.id));
            }
        }
        for ((target, sequence), order_id) in &self.sequence_orders {
            let order = self
                .orders
                .get(order_id)
                .ok_or_else(|| format!("sequence {sequence} maps to missing order {order_id}"))?;
            if order.target != *target || order.engine_sequence != Some(*sequence) {
                return Err(format!(
                    "sequence {sequence} on target {target} does not match order {}",
                    order.id
                ));
            }
        }
        for order in self.orders.values() {
            if let Some(sequence) = order.engine_sequence
                && self.sequence_orders.get(&(order.target, sequence)) != Some(&order.id)
            {
                return Err(format!(
                    "order {} is missing its sequence mapping {sequence}",
                    order.id
                ));
            }
        }
        for (settlement_id, hash) in &self.seen_settlements {
            if *hash == 0 {
                return Err(format!(
                    "settlement {settlement_id} has an empty payload hash"
                ));
            }
        }
        if self.terminal_watermark > self.seq {
            return Err(format!(
                "terminal watermark {} exceeds seq {}",
                self.terminal_watermark, self.seq
            ));
        }
        for (seq, order_id) in &self.terminal_orders {
            match self.orders.get(order_id) {
                Some(order) if order.state.is_terminal() && order.updated_seq == *seq => {}
                _ => {
                    return Err(format!(
                        "terminal index entry {order_id} is missing or not terminal"
                    ));
                }
            }
        }
        for order in self.orders.values() {
            if order.state.is_terminal()
                && !self
                    .terminal_orders
                    .contains(&(order.updated_seq, order.id))
            {
                return Err(format!(
                    "terminal order {} is missing from the retention index",
                    order.id
                ));
            }
        }

        for ((order_id, _), record) in &self.outbox {
            if !self.orders.contains_key(order_id) {
                return Err(format!("outbox record for missing order {order_id}"));
            }
            if record.order_id != *order_id {
                return Err("outbox order id mismatch".to_string());
            }
        }
        Ok(())
    }

    /// Sorted snapshot/hash view. Cost is O(n log n) and only paid on snapshot
    /// or recovery, not on every apply.
    pub fn canonical(&self) -> CanonicalState {
        let mut accounts = self
            .accounts
            .iter()
            .map(|(key, amount)| (*key, *amount))
            .collect::<Vec<_>>();
        accounts.sort_unstable_by_key(|(key, _)| *key);

        let mut holds = self
            .holds
            .iter()
            .map(|(id, hold)| (*id, *hold))
            .collect::<Vec<_>>();
        holds.sort_unstable_by_key(|(id, _)| *id);

        let mut orders = self
            .orders
            .iter()
            .map(|(id, order)| (*id, *order))
            .collect::<Vec<_>>();
        orders.sort_unstable_by_key(|(id, _)| *id);

        let mut outbox = self
            .outbox
            .iter()
            .map(|(key, record)| (*key, *record))
            .collect::<Vec<_>>();
        outbox.sort_unstable_by_key(|(key, _)| *key);

        let mut outbox_leases = self
            .outbox_leases
            .iter()
            .map(|(key, lease)| (*key, *lease))
            .collect::<Vec<_>>();
        outbox_leases.sort_unstable_by_key(|(key, _)| *key);

        let mut seen_external = self.seen_external.iter().copied().collect::<Vec<_>>();
        seen_external.sort_unstable();

        let mut seen_fills = self
            .seen_fills
            .iter()
            .map(|(key, hash)| (*key, *hash))
            .collect::<Vec<_>>();
        seen_fills.sort_unstable_by_key(|(key, _)| *key);

        let mut sequence_orders = self
            .sequence_orders
            .iter()
            .map(|(key, order_id)| (*key, *order_id))
            .collect::<Vec<_>>();
        sequence_orders.sort_unstable_by_key(|(key, _)| *key);

        let mut engine_cursors = self
            .engine_cursors
            .iter()
            .map(|(key, cursor)| (*key, *cursor))
            .collect::<Vec<_>>();
        engine_cursors.sort_unstable_by_key(|(key, _)| *key);

        let mut seen_settlements = self
            .seen_settlements
            .iter()
            .map(|(key, hash)| (*key, *hash))
            .collect::<Vec<_>>();
        seen_settlements.sort_unstable_by_key(|(key, _)| *key);

        let target_status = self
            .target_status
            .iter()
            .map(|(target, status)| (*target, status.clone()))
            .collect();

        let mut client_order_ids = self
            .client_order_ids
            .iter()
            .map(|(order_id, client_order_id)| (*order_id, client_order_id.clone()))
            .collect::<Vec<_>>();
        client_order_ids.sort_unstable_by_key(|(order_id, _)| *order_id);

        let mut grid_strategies = self
            .grid_strategies
            .iter()
            .map(|(id, record)| (*id, record.clone()))
            .collect::<Vec<_>>();
        grid_strategies.sort_unstable_by_key(|(id, _)| *id);

        let mut grid_by_client = self
            .grid_by_client
            .iter()
            .map(|(key, id)| (key.clone(), *id))
            .collect::<Vec<_>>();
        grid_by_client.sort_unstable();

        let mut strategy_holds = self
            .strategy_holds
            .iter()
            .map(|(id, strategy_id)| (*id, *strategy_id))
            .collect::<Vec<_>>();
        strategy_holds.sort_unstable_by_key(|(id, _)| *id);

        let mut outbox_traffic_class = self
            .outbox_traffic_class
            .iter()
            .map(|(key, class)| (*key, *class))
            .collect::<Vec<_>>();
        outbox_traffic_class.sort_unstable_by_key(|(key, _)| *key);

        let mut grid_symbol_ids = self
            .grid_symbol_ids
            .iter()
            .map(|(id, symbol_id)| (*id, *symbol_id))
            .collect::<Vec<_>>();
        grid_symbol_ids.sort_unstable_by_key(|(id, _)| *id);

        let mut grid_transfer_receipts = self
            .grid_transfer_receipts
            .iter()
            .map(|(key, revision)| (*key, *revision))
            .collect::<Vec<_>>();
        grid_transfer_receipts.sort_unstable_by_key(|(key, _)| *key);

        CanonicalState {
            accounts,
            holds,
            orders,
            outbox,
            outbox_leases,
            seen_external,
            seen_fills,
            sequence_orders,
            engine_cursors,
            seen_settlements,
            target_status,
            seq: self.seq,
            terminal_watermark: self.terminal_watermark,
            client_order_ids,
            grid_strategies,
            grid_by_client,
            grid_transfers: self.grid_transfers.clone(),
            grid_policy: self.grid_policy.clone(),
            strategy_holds,
            outbox_traffic_class,
            next_strategy_id: self.next_strategy_id,
            grid_symbol_ids,
            grid_transfer_receipts,
        }
    }

    pub fn from_canonical(canonical: CanonicalState) -> Self {
        let mut state = Self {
            accounts: FxHashMap::with_capacity_and_hasher(
                canonical.accounts.len(),
                Default::default(),
            ),
            holds: FxHashMap::with_capacity_and_hasher(canonical.holds.len(), Default::default()),
            orders: FxHashMap::with_capacity_and_hasher(canonical.orders.len(), Default::default()),
            client_orders: FxHashMap::with_capacity_and_hasher(
                canonical.orders.len(),
                Default::default(),
            ),
            client_order_ids: canonical.client_order_ids.into_iter().collect(),
            outbox: FxHashMap::with_capacity_and_hasher(canonical.outbox.len(), Default::default()),
            outbox_leases: FxHashMap::default(),
            seen_external: FxHashSet::with_capacity_and_hasher(
                canonical.seen_external.len(),
                Default::default(),
            ),
            seen_fills: FxHashMap::with_capacity_and_hasher(
                canonical.seen_fills.len(),
                Default::default(),
            ),
            sequence_orders: FxHashMap::with_capacity_and_hasher(
                canonical.sequence_orders.len(),
                Default::default(),
            ),
            engine_cursors: FxHashMap::with_capacity_and_hasher(
                canonical.engine_cursors.len(),
                Default::default(),
            ),
            seen_settlements: FxHashMap::with_capacity_and_hasher(
                canonical.seen_settlements.len(),
                Default::default(),
            ),
            target_status: BTreeMap::new(),
            terminal_orders: std::collections::BTreeSet::new(),
            terminal_watermark: canonical.terminal_watermark,
            seq: canonical.seq,
            journal: None,
            grid_strategies: canonical.grid_strategies.into_iter().collect(),
            grid_by_client: canonical.grid_by_client.into_iter().collect(),
            grid_by_user: FxHashMap::default(),
            grid_transfers: canonical.grid_transfers,
            grid_transfer_receipts: canonical.grid_transfer_receipts.into_iter().collect(),
            grid_policy: canonical.grid_policy,
            strategy_holds: canonical.strategy_holds.into_iter().collect(),
            outbox_traffic_class: canonical.outbox_traffic_class.into_iter().collect(),
            next_strategy_id: canonical.next_strategy_id,
            grid_symbol_ids: canonical.grid_symbol_ids.into_iter().collect(),
            projection_enabled: false,
            projection_touched: None,
            pending_projection: Vec::new(),
        };
        state.accounts.extend(canonical.accounts);
        state.holds.extend(canonical.holds);
        for record in state.grid_strategies.values() {
            state
                .grid_by_user
                .entry(record.owner_user_id)
                .or_default()
                .push(record.strategy_id);
        }
        for ids in state.grid_by_user.values_mut() {
            ids.sort_unstable();
        }
        for (id, order) in canonical.orders {
            state
                .client_orders
                .insert((order.user, order.target, order.client_key), id);
            state.orders.insert(id, order);
        }
        state.outbox.extend(canonical.outbox);
        state.outbox_leases.extend(canonical.outbox_leases);
        state.seen_external.extend(canonical.seen_external);
        state.seen_fills.extend(canonical.seen_fills);
        state.sequence_orders.extend(canonical.sequence_orders);
        state.engine_cursors.extend(canonical.engine_cursors);
        state.seen_settlements.extend(canonical.seen_settlements);
        state.target_status.extend(canonical.target_status);
        state.terminal_orders = state
            .orders
            .values()
            .filter(|order| order.state.is_terminal())
            .map(|order| (order.updated_seq, order.id))
            .collect();
        state.prune_terminal_orders();
        state
    }

    pub fn state_hash(&self) -> Result<[u8; 32], postcard::Error> {
        let bytes = postcard::to_allocvec(&self.canonical())?;
        Ok(*blake3::hash(&bytes).as_bytes())
    }
}

fn open_volume(order: &OrderIntent) -> Result<Fixed, LedgerErrorCode> {
    let open = sub_fixed(order.volume, order.filled_volume)?;
    if open <= Fixed::ZERO {
        Err(LedgerErrorCode::OrderTerminal)
    } else {
        Ok(open)
    }
}

fn fill_state(filled: Fixed, volume: Fixed) -> OrderState {
    if filled >= volume {
        OrderState::Filled
    } else {
        OrderState::PartiallyFilled
    }
}

fn settled_outcome(taker: &OrderIntent, maker: &OrderIntent) -> LedgerOutcome {
    LedgerOutcome::Settled {
        taker_order: taker.id,
        maker_order: maker.id,
        taker_state: taker.state,
        maker_state: maker.state,
        taker_filled: taker.filled_volume,
        maker_filled: maker.filled_volume,
    }
}

fn add_fixed(left: Fixed, right: Fixed) -> Result<Fixed, LedgerErrorCode> {
    left.raw()
        .checked_add(right.raw())
        .map(Fixed::from_raw)
        .ok_or(LedgerErrorCode::InvalidAmount)
}

fn sub_fixed(left: Fixed, right: Fixed) -> Result<Fixed, LedgerErrorCode> {
    left.raw()
        .checked_sub(right.raw())
        .map(Fixed::from_raw)
        .ok_or(LedgerErrorCode::InvalidAmount)
}

/// How much a hold must gain to cover `required`. The order mirror and the
/// hold bucket are normally equal; taking the smaller conserves the invariant
/// even if they have drifted.
fn hold_shortfall(remaining: Fixed, hold_amount: Fixed, required: Fixed) -> Fixed {
    let held = remaining.min(hold_amount);
    if held >= required {
        Fixed::ZERO
    } else {
        Fixed::from_raw(required.raw() - held.raw())
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_payload_hash(
    taker_order: OrderId,
    maker_order: OrderId,
    price: Fixed,
    volume: Fixed,
    notional: Fixed,
    taker_fee: Fixed,
    taker_fee_asset: AssetId,
    maker_fee: Fixed,
    maker_fee_asset: AssetId,
) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    mix(&taker_order.to_le_bytes());
    mix(&maker_order.to_le_bytes());
    mix(&price.raw().to_le_bytes());
    mix(&volume.raw().to_le_bytes());
    mix(&notional.raw().to_le_bytes());
    mix(&taker_fee.raw().to_le_bytes());
    mix(&taker_fee_asset.to_le_bytes());
    mix(&maker_fee.raw().to_le_bytes());
    mix(&maker_fee_asset.to_le_bytes());
    hash
}

const MAX_SETTLE_BATCH: usize = 1024;
const MAX_ENGINE_EVENTS: usize = 1024;
/// Completed outbox records kept for the console. Pending/Dead records are
/// never pruned.
const MAX_DONE_OUTBOX: usize = 4096;
/// Retained terminal orders. The cap bounds snapshot/apply growth while a
/// retry inside the window remains idempotent by client key.
const MAX_TERMINAL_ORDERS: usize = 100_000;
/// Prune in batches so a terminal transition does not scan the whole map.
const TERMINAL_PRUNE_SLACK: usize = 1_000;

fn posting_fill_hash(posting: &SpotPosting) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    mix(&posting.order_sequence.to_le_bytes());
    mix(&[match posting.role {
        PostingRole::Taker => 0,
        PostingRole::Maker => 1,
    }]);
    mix(&posting.price.raw().to_le_bytes());
    mix(&posting.volume.raw().to_le_bytes());
    mix(&posting.notional.raw().to_le_bytes());
    mix(&posting.fee.raw().to_le_bytes());
    mix(&[match posting.fee_leg {
        FeeLeg::Base => 0,
        FeeLeg::Quote => 1,
    }]);
    hash
}

fn fee_asset(order: &OrderIntent, leg: FeeLeg) -> AssetId {
    match leg {
        FeeLeg::Base => order.base_asset,
        FeeLeg::Quote => order.quote_asset,
    }
}

fn settlement_hash(fills: &[FillInstruction]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for fill in fills {
        let mut mix = |bytes: &[u8]| {
            for byte in bytes {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        };
        mix(&fill.event.0.to_le_bytes());
        mix(&fill.event.1.to_le_bytes());
        mix(&fill.event.2.to_le_bytes());
        mix(&fill.event.3.to_le_bytes());
        mix(&fill.taker_order.to_le_bytes());
        mix(&fill.maker_order.to_le_bytes());
        mix(&fill.price.raw().to_le_bytes());
        mix(&fill.volume.raw().to_le_bytes());
        mix(&fill.notional.raw().to_le_bytes());
        mix(&fill.taker_fee.raw().to_le_bytes());
        mix(&fill.taker_fee_asset.to_le_bytes());
        mix(&fill.maker_fee.raw().to_le_bytes());
        mix(&fill.maker_fee_asset.to_le_bytes());
    }
    hash.max(1)
}

/// Compare the original instructions, independent of the current amended
/// terms, intake timestamp, engine identity and book-managed state.
fn same_execution_terms(a: &Order, b: &Order) -> bool {
    a.live == b.live
        && a.side == b.side
        && a.symbol_id == b.symbol_id
        && a.price == b.price
        && a.volume == b.volume
        && a.volume_unit == b.volume_unit
        && a.requested_volume == b.requested_volume
        && a.requested_volume_unit == b.requested_volume_unit
        && a.maker_fee_rate == b.maker_fee_rate
        && a.taker_fee_rate == b.taker_fee_rate
        && a.owner_id == b.owner_id
        && a.tif == b.tif
        && a.post_only == b.post_only
        && a.market_to_limit == b.market_to_limit
        && a.trail_offset == b.trail_offset
        && a.peg == b.peg
        && a.peg_offset == b.peg_offset
        && a.stop_price == b.stop_price
        && a.display_volume == b.display_volume
}

fn positive(amount: Fixed) -> Result<(), LedgerErrorCode> {
    if amount.raw() <= 0 {
        Err(LedgerErrorCode::InvalidAmount)
    } else {
        Ok(())
    }
}

fn neg(amount: Fixed) -> Fixed {
    Fixed::from_raw(-amount.raw())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: AssetId = 1;
    const QUOTE: AssetId = 2;

    fn engine_order(side: OrderSide, price: i128, volume: i128) -> Order {
        let side = match side {
            OrderSide::Buy => matchengine_raft::order_book::OrderSide::Buy,
            OrderSide::Sell => matchengine_raft::order_book::OrderSide::Sell,
        };
        let mut order = Order::new(side, Fixed::from_units(price), Fixed::from_units(volume), 0);
        order.symbol_id = 1;
        order
    }

    fn deposit(state: &mut LedgerState, user: UserId, asset: AssetId, units: i128, ext: u128) {
        let response = state.apply(&LedgerCommand::Deposit {
            user,
            asset,
            amount: Fixed::from_units(units),
            external_ref: ext,
        });
        assert!(response.is_ok(), "{response}");
    }

    #[test]
    fn bridge_debit_replays_success_and_rejection_after_restore() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 100, 1);
        let debit = |external_ref, units| LedgerCommand::BridgeWithdraw {
            user: 7,
            asset: QUOTE,
            amount: Fixed::from_units(units),
            external_ref,
        };
        let insufficient = LedgerOutcome::Rejected {
            code: LedgerErrorCode::InsufficientFunds,
        };
        let ambiguous = LedgerOutcome::Rejected {
            code: LedgerErrorCode::DuplicateExternalRef,
        };
        assert!(state.apply(&debit(10, 100)).is_ok());
        assert_eq!(state.apply(&debit(11, 100)).outcome, insufficient);
        let legacy = LedgerCommand::Withdraw {
            user: 7,
            asset: QUOTE,
            amount: Fixed::from_units(100),
            external_ref: 12,
        };
        assert_eq!(state.apply(&legacy).outcome, insufficient);

        let mut state = LedgerState::from_canonical(state.canonical());
        assert!(state.apply(&debit(10, 100)).is_ok());
        assert_eq!(state.available(7, QUOTE), Fixed::ZERO);
        deposit(&mut state, 7, QUOTE, 300, 2);
        assert!(state.apply(&debit(10, 100)).is_ok());
        assert_eq!(state.apply(&debit(10, 99)).outcome, ambiguous);
        assert_eq!(state.apply(&debit(11, 100)).outcome, insufficient);
        assert_eq!(state.apply(&debit(12, 100)).outcome, ambiguous);
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(300));
        state.validate().unwrap();
    }

    #[test]
    fn single_command_reports_the_post_apply_watermark() {
        let mut state = LedgerState::default();
        let response = state.apply(&LedgerCommand::Deposit {
            user: 7,
            asset: QUOTE,
            amount: Fixed::from_units(100),
            external_ref: 1,
        });
        assert!(response.is_ok());
        assert_eq!(response.seq, 1);
        assert_eq!(state.seq(), 1);
    }

    #[test]
    fn batch_applies_each_command_with_its_own_sequence() {
        let mut state = LedgerState::default();
        let batch = LedgerCommand::Batch {
            commands: vec![
                LedgerCommand::Deposit {
                    user: 7,
                    asset: QUOTE,
                    amount: Fixed::from_units(100),
                    external_ref: 1,
                },
                LedgerCommand::Deposit {
                    user: 7,
                    asset: QUOTE,
                    amount: Fixed::from_units(50),
                    external_ref: 2,
                },
                // A failing sub-command is rejected on its own; it must not
                // roll back or poison the rest of the entry.
                LedgerCommand::Deposit {
                    user: 7,
                    asset: QUOTE,
                    amount: Fixed::from_units(1),
                    external_ref: 1,
                },
            ],
        };

        let response = state.apply(&batch);
        assert!(matches!(
            response.outcome,
            LedgerOutcome::Batch { applied: 3 }
        ));
        assert_eq!(response.batch.len(), 3);
        assert_eq!(response.batch[0].seq, 1);
        assert_eq!(response.batch[1].seq, 2);
        assert_eq!(response.batch[2].seq, 3);
        assert!(response.batch[0].is_ok());
        assert!(response.batch[1].is_ok());
        assert_eq!(
            response.batch[2].outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::DuplicateExternalRef
            }
        );
        assert_eq!(state.seq, 3);
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(150));
    }

    #[test]
    fn placement_batch_rolls_back_all_reservations_on_any_rejection() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        let placement = |order_id: OrderId, hold: i128, client_order_id: &str| {
            LedgerCommand::PlaceIntentWithClientOrderId {
                order_id,
                client_key: order_id,
                user: 7,
                target: 1,
                side: OrderSide::Buy,
                base_asset: BASE,
                quote_asset: QUOTE,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(10),
                hold_id: order_id + 1_000,
                hold_asset: QUOTE,
                hold_amount: Fixed::from_units(hold),
                client_order_id: client_order_id.to_string(),
                engine_order: engine_order(OrderSide::Buy, 100, 10),
            }
        };
        let valid = placement(10, 1_000, "spot-batch-good");
        // A hold below the buy's 1,000 notional is rejected after the first
        // valid reservation in the same batch entry.
        let invalid = placement(11, 999, "spot-batch-bad");
        let response = state.apply(&LedgerCommand::Batch {
            commands: vec![valid.clone(), invalid],
        });
        assert_eq!(response.batch.len(), 2);
        assert!(matches!(
            response.batch[0].outcome,
            LedgerOutcome::Intent {
                order_id: 10,
                state: OrderState::PendingSubmit,
                ..
            }
        ));
        assert_eq!(
            response.batch[1].outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::InvalidAmount
            }
        );
        assert!(state.order(10).is_none());
        assert!(state.client_order(7, 1, 10).is_none());
        assert!(state.client_order_id(10).is_none());
        assert!(state.pending_outbox(10).is_empty());
        assert!(state.holds().is_empty());
        assert!(state.orders().is_empty());
        assert!(state.outbox().is_empty());
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(10_000));
        assert_eq!(state.held(7, QUOTE), Fixed::ZERO);
        state.validate().unwrap();

        let failed_first = state.apply(&LedgerCommand::Batch {
            commands: vec![
                LedgerCommand::PlaceIntentWithClientOrderId {
                    order_id: 12,
                    client_key: 12,
                    user: 7,
                    target: 1,
                    side: OrderSide::Buy,
                    base_asset: BASE,
                    quote_asset: QUOTE,
                    price: Fixed::from_units(100),
                    volume: Fixed::from_units(10),
                    hold_id: 1_012,
                    hold_asset: QUOTE,
                    hold_amount: Fixed::from_units(999),
                    client_order_id: "spot-batch-bad-first".to_string(),
                    engine_order: engine_order(OrderSide::Buy, 100, 10),
                },
                placement(13, 1_000, "spot-batch-good-second"),
            ],
        });
        assert_eq!(
            failed_first.batch[0].outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::InvalidAmount
            }
        );
        assert!(state.order(13).is_none());
        assert!(state.client_order(7, 1, 13).is_none());
        assert!(state.client_order_id(13).is_none());
        assert!(state.pending_outbox(13).is_empty());
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(10_000));
        state.validate().unwrap();

        let retried = state.apply(&valid);
        assert!(matches!(
            retried.outcome,
            LedgerOutcome::Intent {
                order_id: 10,
                state: OrderState::PendingSubmit,
                ..
            }
        ));
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(9_000));
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(1_000));
        assert_eq!(state.pending_outbox(10).len(), 1);
        assert_eq!(state.client_order_id(10), Some("spot-batch-good"));
        state.validate().unwrap();
    }

    #[test]
    fn rolled_back_placement_batch_rewrites_projection_deltas_to_restored_rows() {
        let mut state = LedgerState::default();
        state.enable_projection_journal();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        let _ = state.take_projection_entries();
        let placement = |order_id: OrderId, hold: i128, client_order_id: &str| {
            LedgerCommand::PlaceIntentWithClientOrderId {
                order_id,
                client_key: order_id,
                user: 7,
                target: 1,
                side: OrderSide::Buy,
                base_asset: BASE,
                quote_asset: QUOTE,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(10),
                hold_id: order_id + 1_000,
                hold_asset: QUOTE,
                hold_amount: Fixed::from_units(hold),
                client_order_id: client_order_id.to_string(),
                engine_order: engine_order(OrderSide::Buy, 100, 10),
            }
        };
        let response = state.apply(&LedgerCommand::Batch {
            commands: vec![
                placement(10, 1_000, "spot-batch-good"),
                placement(11, 999, "spot-batch-bad"),
            ],
        });
        assert_eq!(response.batch.len(), 2);
        assert!(response.batch[0].is_ok());
        assert!(matches!(
            response.batch[1].outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::InvalidAmount
            }
        ));
        let entries = state.take_projection_entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].seq, 2);
        assert_eq!(entries[1].seq, 3);
        for entry in &entries {
            assert!(entry.delta.orders.iter().all(|(_, row)| row.is_none()));
            assert!(entry.delta.holds.iter().all(|(_, row)| row.is_none()));
            assert!(entry.delta.outbox.iter().all(|(_, row)| row.is_none()));
            assert!(entry.delta.accounts.iter().all(|(key, row)| {
                assert_eq!(
                    *row,
                    state.accounts.get(key).copied(),
                    "account row must match restored state"
                );
                true
            }));
        }
        let restored_available = state.available(7, QUOTE);
        assert!(!entries[0].delta.accounts.is_empty());
        assert_eq!(
            entries[0]
                .delta
                .accounts
                .iter()
                .find(|(key, _)| key.owner == AccountOwner::User(7)
                    && key.bucket == Bucket::Available)
                .unwrap()
                .1,
            Some(restored_available)
        );
        state.validate().unwrap();
    }

    #[test]
    fn snapshot_validation_accepts_oversized_client_order_ids() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        let oversized = "x".repeat(200);
        let response = state.apply(&LedgerCommand::PlaceIntentWithClientOrderId {
            order_id: 20,
            client_key: 20,
            user: 7,
            target: 1,
            side: OrderSide::Buy,
            base_asset: BASE,
            quote_asset: QUOTE,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(10),
            hold_id: 1_020,
            hold_asset: QUOTE,
            hold_amount: Fixed::from_units(1_000),
            client_order_id: oversized.clone(),
            engine_order: engine_order(OrderSide::Buy, 100, 10),
        });
        assert!(matches!(
            response.outcome,
            LedgerOutcome::Intent { order_id: 20, .. }
        ));
        assert_eq!(state.client_order_id(20), Some(oversized.as_str()));
        state.validate().unwrap();
        let restored = LedgerState::from_canonical(state.canonical());
        assert_eq!(restored.client_order_id(20), Some(oversized.as_str()));
        restored.validate().unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    fn place_buy(
        state: &mut LedgerState,
        order: OrderId,
        key: ClientKey,
        user: UserId,
        price: i128,
        volume: i128,
        hold: i128,
    ) -> LedgerResponse {
        state.apply(&LedgerCommand::PlaceIntent {
            order_id: order,
            client_key: key,
            user,
            target: 1,
            side: OrderSide::Buy,
            base_asset: BASE,
            quote_asset: QUOTE,
            price: Fixed::from_units(price),
            volume: Fixed::from_units(volume),
            hold_id: order + 1_000,
            hold_asset: QUOTE,
            hold_amount: Fixed::from_units(hold),
            engine_order: engine_order(OrderSide::Buy, price, volume),
        })
    }

    fn place_sell(
        state: &mut LedgerState,
        order: OrderId,
        key: ClientKey,
        user: UserId,
        price: i128,
        volume: i128,
    ) -> LedgerResponse {
        state.apply(&LedgerCommand::PlaceIntent {
            order_id: order,
            client_key: key,
            user,
            target: 1,
            side: OrderSide::Sell,
            base_asset: BASE,
            quote_asset: QUOTE,
            price: Fixed::from_units(price),
            volume: Fixed::from_units(volume),
            hold_id: order + 1_000,
            hold_asset: BASE,
            hold_amount: Fixed::from_units(volume),
            engine_order: engine_order(OrderSide::Sell, price, volume),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn settle(
        state: &mut LedgerState,
        event: FillKey,
        taker: OrderId,
        maker: OrderId,
        price: i128,
        volume: i128,
        taker_fee: i128,
        maker_fee: i128,
    ) -> LedgerResponse {
        state.apply(&LedgerCommand::SettleFill {
            event,
            taker_order: taker,
            maker_order: maker,
            price: Fixed::from_units(price),
            volume: Fixed::from_units(volume),
            notional: Fixed::from_units(price * volume),
            taker_fee: Fixed::from_units(taker_fee),
            taker_fee_asset: QUOTE,
            maker_fee: Fixed::from_units(maker_fee),
            maker_fee_asset: QUOTE,
        })
    }

    fn intent_state(response: &LedgerResponse) -> OrderState {
        match response.outcome {
            LedgerOutcome::Intent { state, .. } => state,
            _ => panic!("expected intent outcome, got {response}"),
        }
    }

    #[test]
    fn bind_orders_binds_a_batch_and_rejects_a_conflict_atomically() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 1, 100);
        place_buy(&mut state, 101, 901, 7, 100, 1, 100);
        let bound = state.apply(&LedgerCommand::BindOrders {
            engine_id: 1,
            binds: vec![(100, 7), (101, 8)],
        });
        assert!(bound.is_ok(), "{bound}");
        assert_eq!(state.order(100).unwrap().engine_sequence, Some(7));
        assert_eq!(state.order(101).unwrap().engine_sequence, Some(8));
        assert_eq!(state.order_view(100).unwrap().submit, OutboxState::Done);
        state.validate().unwrap();

        place_buy(&mut state, 102, 902, 7, 100, 1, 100);
        place_buy(&mut state, 103, 903, 7, 100, 1, 100);
        let conflict = state.apply(&LedgerCommand::BindOrders {
            engine_id: 1,
            binds: vec![(102, 9), (103, 7)],
        });
        assert!(!conflict.is_ok(), "{conflict}");
        assert_eq!(state.order(102).unwrap().engine_sequence, None);
        assert_eq!(state.order(103).unwrap().engine_sequence, None);
        state.validate().unwrap();
    }

    #[test]
    fn bind_and_finish_records_the_sequence_and_releases_the_hold() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 1, 100);
        let response = state.apply(&LedgerCommand::BindAndFinish {
            order_id: 100,
            engine_id: 1,
            engine_sequence: 7,
            state: OrderState::Cancelled,
        });
        assert!(response.is_ok(), "{response}");
        let order = state.order(100).unwrap();
        assert_eq!(order.state, OrderState::Cancelled);
        assert_eq!(order.engine_sequence, Some(7));
        assert_eq!(state.held(7, QUOTE), Fixed::ZERO);
        assert_eq!(state.order_by_sequence(1, 7).unwrap().id, 100);
        assert_eq!(state.order_view(100).unwrap().submit, OutboxState::Done);
        state.validate().unwrap();

        let repeated = state.apply(&LedgerCommand::BindAndFinish {
            order_id: 100,
            engine_id: 1,
            engine_sequence: 7,
            state: OrderState::Cancelled,
        });
        assert!(repeated.is_ok(), "{repeated}");
        state.validate().unwrap();

        let stale = state.apply(&LedgerCommand::BindAndFinish {
            order_id: 100,
            engine_id: 1,
            engine_sequence: 8,
            state: OrderState::Cancelled,
        });
        assert!(!stale.is_ok(), "{stale}");
        let invalid = state.apply(&LedgerCommand::BindAndFinish {
            order_id: 100,
            engine_id: 1,
            engine_sequence: 8,
            state: OrderState::Open,
        });
        assert!(!invalid.is_ok(), "{invalid}");
        state.validate().unwrap();
    }

    #[test]
    fn close_only_target_blocks_new_places_and_amends_but_allows_cancel() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 1_000, 1);
        let first = place_buy(&mut state, 200, 900, 7, 100, 1, 100);
        assert!(first.is_ok(), "{first}");
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(100));

        let closed = state.apply(&LedgerCommand::SetTargetStatus {
            target: 1,
            close_only: true,
            reason: "cursor expired".to_string(),
        });
        assert!(closed.is_ok(), "{closed}");
        assert_eq!(
            closed.outcome,
            LedgerOutcome::TargetStatus {
                target: 1,
                close_only: true
            }
        );

        let blocked = place_buy(&mut state, 201, 901, 7, 100, 1, 100);
        assert_eq!(
            blocked.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::TargetClosed
            }
        );
        let amend = state.apply(&LedgerCommand::AmendIntent {
            order_id: 200,
            new_price: Fixed::from_units(101),
            new_volume: Fixed::from_units(1),
            new_hold_amount: Fixed::from_units(101),
        });
        assert_eq!(
            amend.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::TargetClosed
            }
        );
        // The rejected place/amend did not move funds or mutate the order.
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(100));
        assert_eq!(state.order(200).unwrap().price, Fixed::from_units(100));

        // Close-only still permits risk-reducing cancels.
        let cancel = state.apply(&LedgerCommand::CancelIntent { order_id: 200 });
        assert!(cancel.is_ok(), "{cancel}");
        assert!(state.order(200).unwrap().cancel_pending);

        let reopened = state.apply(&LedgerCommand::SetTargetStatus {
            target: 1,
            close_only: false,
            reason: String::new(),
        });
        assert!(reopened.is_ok(), "{reopened}");
        let allowed = place_buy(&mut state, 202, 902, 7, 100, 1, 100);
        assert!(allowed.is_ok(), "{allowed}");
        state.validate().unwrap();
    }

    #[test]
    fn quarantine_outbox_retains_the_hold_and_marks_the_order_unknown() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 1, 100);
        let response = state.apply(&LedgerCommand::QuarantineOutbox {
            order_id: 100,
            kind: OutboxKind::Submit,
            reason: "outbox older than the engine dedupe window".to_string(),
        });
        assert!(response.is_ok(), "{response}");
        let order = state.order(100).unwrap();
        assert_eq!(order.state, OrderState::Unknown);
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(100));
        assert_eq!(
            state.order_view(100).unwrap().submit,
            OutboxState::Quarantined
        );
        assert!(state.pending_outbox(10).is_empty());
        state.validate().unwrap();

        let repeated = state.apply(&LedgerCommand::QuarantineOutbox {
            order_id: 100,
            kind: OutboxKind::Submit,
            reason: "again".to_string(),
        });
        assert!(!repeated.is_ok(), "{repeated}");
        state.validate().unwrap();

        // Only unbound Submit quarantines are bulk-rejectable. A retry of the
        // same client key must still resolve to the terminal outcome while the
        // intent is retained.
        assert_eq!(state.quarantined_unbound_orders(0, 10), vec![100]);
        assert_eq!(state.quarantined_counts(0), (1, 0));
        let pruned = state.apply(&LedgerCommand::Batch {
            commands: vec![LedgerCommand::RejectOrder { order_id: 100 }],
        });
        assert!(pruned.is_ok(), "{pruned}");
        assert_eq!(state.order(100).unwrap().state, OrderState::Rejected);
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(10_000));
        assert_eq!(state.held(7, QUOTE), Fixed::ZERO);
        assert_eq!(state.order_view(100).unwrap().submit, OutboxState::Done);
        assert_eq!(
            state.quarantined_unbound_orders(0, 10),
            Vec::<OrderId>::new()
        );
        assert_eq!(state.quarantined_counts(0), (0, 0));
        assert_eq!(state.stats().outbox_quarantined_unbound, 0);
        assert_eq!(state.stats().terminal_orders, 1);
        let retry = place_buy(&mut state, 100, 900, 7, 100, 1, 100);
        assert_eq!(intent_state(&retry), OrderState::Rejected);
        state.validate().unwrap();

        // Once the bounded terminal window prunes it, a retry can create a
        // fresh intent under the same client key, matching the engine's finite
        // client-order-id window.
        state.prune_terminal_orders_to(0);
        assert!(state.order(100).is_none());
        let fresh = place_buy(&mut state, 101, 900, 7, 100, 1, 100);
        assert_eq!(intent_state(&fresh), OrderState::PendingSubmit);
        state.validate().unwrap();
    }

    #[test]
    fn cancel_intent_reopens_a_quarantined_cancel_record() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 1, 100);
        bind(&mut state, 100, 7, 10);
        assert!(
            state
                .apply(&LedgerCommand::CancelIntent { order_id: 100 })
                .is_ok()
        );
        assert!(
            state
                .apply(&LedgerCommand::QuarantineOutbox {
                    order_id: 100,
                    kind: OutboxKind::Cancel,
                    reason: "stale cancel".to_string(),
                })
                .is_ok()
        );
        let quarantined = *state.order(100).unwrap();
        assert_eq!(quarantined.state, OrderState::Unknown);
        assert!(quarantined.cancel_pending);
        assert_eq!(
            state.order_view(100).unwrap().cancel,
            Some(OutboxState::Quarantined)
        );
        assert!(state.pending_outbox(10).is_empty());

        let retry = state.apply(&LedgerCommand::CancelIntent { order_id: 100 });
        assert!(retry.is_ok(), "{retry}");
        let view = state.order_view(100).unwrap();
        assert!(view.order.cancel_pending);
        assert_eq!(view.cancel, Some(OutboxState::Pending));
        assert_eq!(state.pending_outbox(10).len(), 1);
        assert_eq!(state.pending_outbox(10)[0].kind, OutboxKind::Cancel);
        state.validate().unwrap();
    }

    #[test]
    fn quarantine_counts_keep_bound_records_for_manual_reconciliation() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 1, 100);
        let bound = state.apply(&LedgerCommand::BindOrder {
            order_id: 100,
            engine_id: 1,
            engine_sequence: 7,
        });
        assert!(bound.is_ok(), "{bound}");
        let cancel = state.apply(&LedgerCommand::CancelIntent { order_id: 100 });
        assert!(cancel.is_ok(), "{cancel}");
        let quarantined = state.apply(&LedgerCommand::QuarantineOutbox {
            order_id: 100,
            kind: OutboxKind::Cancel,
            reason: "cancel outbox older than the engine dedupe window".to_string(),
        });
        assert!(quarantined.is_ok(), "{quarantined}");
        assert_eq!(
            state.quarantined_unbound_orders(0, 10),
            Vec::<OrderId>::new()
        );
        assert_eq!(state.quarantined_counts(0), (0, 1));
        assert_eq!(state.stats().outbox_quarantined_bound, 1);
        state.validate().unwrap();
    }

    #[test]
    fn place_intent_is_atomic_idempotent_and_moves_available_to_held() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        state.validate().unwrap();

        let placed = place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        assert_eq!(intent_state(&placed), OrderState::PendingSubmit);
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(9_000));
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(1_000));
        assert_eq!(state.holds()[&1_100].remaining, Fixed::from_units(1_000));
        assert_eq!(state.pending_outbox(10).len(), 1);
        state.validate().unwrap();

        let duplicate = place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        assert_eq!(intent_state(&duplicate), OrderState::PendingSubmit);
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(9_000));
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(1_000));

        let mismatch = place_buy(&mut state, 100, 900, 7, 101, 10, 1_010);
        assert_eq!(
            mismatch.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::DuplicateClientKey
            }
        );
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(1_000));
        state.validate().unwrap();
    }

    #[test]
    fn retry_checks_original_execution_terms_even_after_amendment() {
        use matchengine_raft::order_book::TimeInForce;

        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        let place = |engine_order| LedgerCommand::PlaceIntentWithClientOrderId {
            order_id: 100,
            client_key: 900,
            client_order_id: "key".into(),
            user: 7,
            target: 1,
            side: OrderSide::Buy,
            base_asset: BASE,
            quote_asset: QUOTE,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(10),
            hold_id: 1100,
            hold_asset: QUOTE,
            hold_amount: Fixed::from_units(1000),
            engine_order,
        };
        let original = engine_order(OrderSide::Buy, 100, 10);
        assert!(state.apply(&place(original)).is_ok());
        bind(&mut state, 100, 7, 10);
        assert!(
            state
                .apply(&LedgerCommand::AmendIntent {
                    order_id: 100,
                    new_price: Fixed::from_units(90),
                    new_volume: Fixed::from_units(10),
                    new_hold_amount: Fixed::from_units(900),
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&LedgerCommand::ConfirmAmend { order_id: 100 })
                .is_ok()
        );
        let mut retry = original;
        retry.timestamp = 1234;
        assert!(state.apply(&place(retry)).is_ok());
        for changed in [
            Order {
                tif: TimeInForce::Ioc,
                ..retry
            },
            Order {
                post_only: true,
                ..retry
            },
            Order {
                stop_price: Fixed::from_units(80),
                ..retry
            },
            Order {
                display_volume: Fixed::from_units(2),
                ..retry
            },
        ] {
            assert_eq!(
                state.apply(&place(changed)).outcome,
                LedgerOutcome::Rejected {
                    code: LedgerErrorCode::DuplicateClientKey
                }
            );
        }
        assert_eq!(state.orders().len(), 1);
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(900));
        state.validate().unwrap();
    }

    #[test]
    fn outbox_claim_is_exclusive_until_expiry_and_clears_on_completion() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        place_buy(&mut state, 101, 901, 7, 100, 10, 1_000);

        let first = state.claim_outbox(11, 1_000, 500, 10, &[1]);
        assert_eq!(first.len(), 2);
        assert_eq!(
            state.outbox_lease(100, OutboxKind::Submit).unwrap().owner,
            11
        );
        assert!(state.claim_outbox(12, 1_100, 500, 10, &[1]).is_empty());
        assert_eq!(state.claim_outbox(11, 1_100, 500, 10, &[1]).len(), 2);
        assert!(state.claim_outbox(12, 1_100, 500, 10, &[2]).is_empty());

        let expired = state.claim_outbox(12, 1_600, 500, 10, &[1]);
        assert_eq!(expired.len(), 2);
        assert_eq!(
            state.outbox_lease(100, OutboxKind::Submit).unwrap().owner,
            12
        );

        let bound = state.apply(&LedgerCommand::BindOrder {
            order_id: 100,
            engine_id: 1,
            engine_sequence: 1,
        });
        assert!(bound.is_ok());
        assert!(state.outbox_lease(100, OutboxKind::Submit).is_none());
        assert!(state.outbox_lease(101, OutboxKind::Submit).is_some());
        assert_eq!(state.claim_outbox(12, 1_700, 500, 10, &[1]).len(), 1);
        state.validate().unwrap();
    }

    #[test]
    fn wait_preview_ignores_the_callers_active_lease_until_expiry() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);

        let claimed = state.claim_outbox(11, 1_000, 500, 10, &[1]);
        assert_eq!(claimed.len(), 1);
        // Claim still renews the same owner's lease.
        assert_eq!(state.claimable_outbox(11, 1_100, 10, &[1]).len(), 1);
        // The idle wait preview treats every active lease as exclusive,
        // including the caller's own, and wakes again only after expiry.
        assert!(
            state
                .claimable_outbox_for_wait(11, 1_100, 10, &[1])
                .is_empty()
        );
        assert_eq!(
            state.claimable_outbox_for_wait(11, 1_500, 10, &[1]).len(),
            1
        );
    }

    #[test]
    fn claim_outbox_retires_stale_pending_outbox_rows() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        bind(&mut state, 100, 7, 10);
        assert!(
            state
                .apply(&LedgerCommand::CancelIntent { order_id: 100 })
                .is_ok()
        );
        assert!(
            state
                .apply(&LedgerCommand::CancelOrder { order_id: 100 })
                .is_ok()
        );
        place_buy(&mut state, 101, 901, 7, 100, 10, 1_000);
        bind(&mut state, 101, 7, 20);

        // Simulate legacy rows left pending on a terminal order and on an
        // already-bound order. Claiming must retire them instead of returning
        // rows the dispatcher would skip forever.
        state
            .outbox
            .get_mut(&(100, OutboxKind::Cancel))
            .unwrap()
            .state = OutboxState::Pending;
        state
            .outbox
            .get_mut(&(101, OutboxKind::Submit))
            .unwrap()
            .state = OutboxState::Pending;
        state.outbox_leases.insert(
            (100, OutboxKind::Cancel),
            OutboxLease {
                owner: 11,
                expires_at_ms: 2_000,
            },
        );

        let claimed = state.claim_outbox(11, 1_000, 500, 10, &[1]);
        assert!(claimed.is_empty());
        assert_eq!(
            state.order_view(100).unwrap().cancel,
            Some(OutboxState::Done)
        );
        assert_eq!(state.order_view(101).unwrap().submit, OutboxState::Done);
        assert_eq!(state.stats().outbox_pending, 0);
        assert_eq!(state.stats().outbox_leases, 0);
        assert_eq!(state.stats().outbox_oldest_lag_seqs, 0);
        state.validate().unwrap();
    }

    #[test]
    fn claim_outbox_removes_legacy_outbox_rows_for_missing_orders() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        state.outbox.insert(
            (999, OutboxKind::Submit),
            OutboxRecord {
                order_id: 999,
                kind: OutboxKind::Submit,
                state: OutboxState::Pending,
                attempts: 3,
                seq: 7,
            },
        );
        state.outbox_leases.insert(
            (999, OutboxKind::Submit),
            OutboxLease {
                owner: 11,
                expires_at_ms: 2_000,
            },
        );

        // A failed batch rollback must restore the legacy row and its lease.
        state.begin_batch_undo();
        let claimed = state.claim_outbox(11, 1_000, 500, 10, &[1]);
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].order_id, 100);
        assert!(!state.outbox.contains_key(&(999, OutboxKind::Submit)));
        assert!(state.outbox_lease(999, OutboxKind::Submit).is_none());
        state.rollback_batch_undo();
        assert_eq!(
            state.outbox.get(&(999, OutboxKind::Submit)).unwrap().state,
            OutboxState::Pending
        );
        assert_eq!(
            state.outbox_lease(999, OutboxKind::Submit).unwrap().owner,
            11
        );

        assert!(
            state
                .claim_outbox(11, 1_000, 500, 10, &[1])
                .iter()
                .all(|record| record.order_id != 999)
        );
        assert!(!state.outbox.contains_key(&(999, OutboxKind::Submit)));
        state.validate().unwrap();
    }

    #[test]
    fn finish_order_retires_a_pending_cancel_on_rejection() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        bind(&mut state, 100, 7, 10);
        assert!(
            state
                .apply(&LedgerCommand::CancelIntent { order_id: 100 })
                .is_ok()
        );
        assert_eq!(
            state.order_view(100).unwrap().cancel,
            Some(OutboxState::Pending)
        );

        let rejected = state.apply(&LedgerCommand::RejectOrder { order_id: 100 });
        assert!(rejected.is_ok(), "{rejected:?}");
        assert_eq!(state.order(100).unwrap().state, OrderState::Rejected);
        assert_eq!(
            state.order_view(100).unwrap().cancel,
            Some(OutboxState::Dead)
        );
        assert_eq!(state.stats().outbox_pending, 0);
        state.validate().unwrap();
    }

    #[test]
    fn reconcile_projection_carries_holds_and_filters_terminal() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        bind(&mut state, 100, 7, 10);
        place_buy(&mut state, 101, 901, 7, 100, 1, 100);
        bind(&mut state, 101, 7, 11);
        assert!(
            state
                .apply(&LedgerCommand::CancelOrder { order_id: 101 })
                .is_ok()
        );

        let open = state.reconcile_orders(1, false, 100);
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].id, 100);
        assert_eq!(open[0].hold_amount, Fixed::from_units(1_000));
        assert_eq!(open[0].hold_remaining, Fixed::from_units(1_000));
        assert_eq!(open[0].engine_sequence, Some(10));

        let all = state.reconcile_orders(1, true, 100);
        assert_eq!(all.len(), 2);
        assert_eq!(state.reconcile_orders(2, false, 100).len(), 0);
        assert_eq!(state.reconcile_orders(1, false, 100).len(), 1);
        state.validate().unwrap();
    }

    #[test]
    fn terminal_orders_are_capped_and_survive_snapshot_restart() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        for (index, order) in [100u128, 101, 102, 103].into_iter().enumerate() {
            place_buy(&mut state, order, 900 + index as u128, 7, 100, 1, 100);
            bind(&mut state, order, 7, 10 + index as u64);
            assert!(
                state
                    .apply(&LedgerCommand::CancelOrder { order_id: order })
                    .is_ok()
            );
        }
        // Keep one open order outside the retention set.
        place_buy(&mut state, 104, 904, 7, 100, 1, 100);
        assert_eq!(state.stats().terminal_orders, 4);
        assert_eq!(state.orders().len(), 5);

        state.enable_projection_journal();
        state.projection_touched = Some(ProjectionTouched::default());
        state.prune_terminal_orders_to(2);
        let touched = state.projection_touched.take().unwrap();
        let delta = state.projection_delta(touched);
        assert!(delta.orders.iter().all(|(_, row)| row.is_none()));
        let retained_history: Vec<_> = delta
            .order_history
            .iter()
            .map(|(id, order)| (*id, order.intent.state))
            .collect();
        assert_eq!(
            retained_history,
            vec![(100, OrderState::Cancelled), (101, OrderState::Cancelled)]
        );
        assert_eq!(state.orders().len(), 3);
        assert_eq!(state.stats().terminal_orders, 2);
        assert!(state.stats().terminal_watermark > 0);
        assert!(state.order(100).is_none());
        assert!(state.order(101).is_none());
        assert!(state.order_by_sequence(1, 10).is_none());
        assert!(state.client_order(7, 1, 900).is_none());
        assert!(state.order(102).is_some());
        assert!(state.order(104).is_some());
        state.validate().unwrap();

        // The pruned state, watermark and index are restored from a snapshot.
        let canonical = state.canonical();
        let watermark = canonical.terminal_watermark;
        let loaded = LedgerState::from_canonical(canonical);
        assert_eq!(loaded.stats().terminal_orders, 2);
        assert_eq!(loaded.stats().terminal_watermark, watermark);
        assert!(loaded.order(100).is_none());
        assert!(loaded.order(102).is_some());
        assert!(loaded.order(104).is_some());
        loaded.validate().unwrap();

        // A client key forgotten by retention can form a new intent; an
        // in-window retry still returns the retained terminal order.
        place_buy(&mut state, 105, 900, 7, 100, 1, 100);
        assert!(state.order(105).is_some());
        let retained = state.apply(&LedgerCommand::PlaceIntent {
            order_id: 106,
            client_key: 902,
            user: 7,
            target: 1,
            side: OrderSide::Buy,
            base_asset: BASE,
            quote_asset: QUOTE,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            hold_id: 1_006,
            hold_asset: QUOTE,
            hold_amount: Fixed::from_units(100),
            engine_order: engine_order(OrderSide::Buy, 100, 1),
        });
        assert_eq!(intent_state(&retained), OrderState::Cancelled);
        assert!(state.order(106).is_none());
        state.validate().unwrap();
    }

    #[test]
    fn cancel_supersedes_a_pending_amend_and_releases_its_delta() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        let amended = state.apply(&LedgerCommand::AmendIntent {
            order_id: 100,
            new_price: Fixed::from_units(100),
            new_volume: Fixed::from_units(20),
            new_hold_amount: Fixed::from_units(2_000),
        });
        assert_eq!(intent_state(&amended), OrderState::PendingSubmit);
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(2_000));

        let cancel = state.apply(&LedgerCommand::CancelIntent { order_id: 100 });
        assert_eq!(intent_state(&cancel), OrderState::PendingSubmit);
        let order = state.order(100).unwrap();
        assert!(order.cancel_pending);
        assert!(order.pending_amend.is_none());
        assert_eq!(order.hold_amount, Fixed::from_units(1_000));
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(1_000));
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(9_000));
        assert_eq!(
            state.order_view(100).unwrap().amend,
            Some(OutboxState::Dead)
        );
        assert_eq!(
            state.order_view(100).unwrap().cancel,
            Some(OutboxState::Pending)
        );
        state.validate().unwrap();
    }

    #[test]
    fn cancel_releases_only_when_the_engine_confirms() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);

        let pending = state.apply(&LedgerCommand::CancelIntent { order_id: 100 });
        assert_eq!(intent_state(&pending), OrderState::PendingSubmit);
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(1_000));
        assert!(state.order(100).unwrap().cancel_pending);
        assert_eq!(
            state.order_view(100).unwrap().cancel,
            Some(OutboxState::Pending)
        );

        let repeated = state.apply(&LedgerCommand::CancelIntent { order_id: 100 });
        assert!(repeated.is_ok());
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(1_000));

        let terminal = state.apply(&LedgerCommand::CancelOrder { order_id: 100 });
        assert_eq!(intent_state(&terminal), OrderState::Cancelled);
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(10_000));
        assert_eq!(state.held(7, QUOTE), Fixed::ZERO);
        assert!(!state.holds().contains_key(&1_100));
        assert_eq!(
            state.order_view(100).unwrap().cancel,
            Some(OutboxState::Done)
        );
        state.validate().unwrap();

        let after = state.apply(&LedgerCommand::CancelOrder { order_id: 100 });
        assert_eq!(intent_state(&after), OrderState::Cancelled);
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(10_000));

        let repeated_cancel = state.apply(&LedgerCommand::CancelIntent { order_id: 100 });
        assert_eq!(intent_state(&repeated_cancel), OrderState::Cancelled);
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(10_000));
        state.validate().unwrap();
    }

    #[test]
    fn amend_reserves_increases_and_releases_reductions_on_confirmation() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);

        let increase = state.apply(&LedgerCommand::AmendIntent {
            order_id: 100,
            new_price: Fixed::from_units(100),
            new_volume: Fixed::from_units(20),
            new_hold_amount: Fixed::from_units(2_000),
        });
        assert_eq!(intent_state(&increase), OrderState::PendingSubmit);
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(8_000));
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(2_000));
        assert_eq!(
            state.order(100).unwrap().hold_amount.raw(),
            Fixed::from_units(2_000).raw()
        );
        state.validate().unwrap();

        let confirmed = state.apply(&LedgerCommand::ConfirmAmend { order_id: 100 });
        assert!(confirmed.is_ok());
        assert_eq!(state.order(100).unwrap().volume, Fixed::from_units(20));
        assert_eq!(state.order(100).unwrap().pending_amend, None);
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(2_000));
        assert_eq!(
            state.order_view(100).unwrap().amend,
            Some(OutboxState::Done)
        );
        state.validate().unwrap();

        state.apply(&LedgerCommand::AmendIntent {
            order_id: 100,
            new_price: Fixed::from_units(100),
            new_volume: Fixed::from_units(5),
            new_hold_amount: Fixed::from_units(500),
        });
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(2_000));
        state.apply(&LedgerCommand::ConfirmAmend { order_id: 100 });
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(9_500));
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(500));
        assert_eq!(state.holds()[&1_100].remaining, Fixed::from_units(500));
        assert_eq!(state.order(100).unwrap().volume, Fixed::from_units(5));
        state.validate().unwrap();
    }

    #[test]
    fn rejected_amend_releases_only_the_reserved_delta() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        state.apply(&LedgerCommand::AmendIntent {
            order_id: 100,
            new_price: Fixed::from_units(100),
            new_volume: Fixed::from_units(20),
            new_hold_amount: Fixed::from_units(2_000),
        });
        let rejected = state.apply(&LedgerCommand::RejectAmend { order_id: 100 });
        assert!(rejected.is_ok());
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(9_000));
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(1_000));
        assert_eq!(state.holds()[&1_100].remaining, Fixed::from_units(1_000));
        assert_eq!(
            state.order(100).unwrap().hold_amount,
            Fixed::from_units(1_000)
        );
        assert_eq!(
            state.order_view(100).unwrap().amend,
            Some(OutboxState::Dead)
        );
        state.validate().unwrap();
    }

    #[test]
    fn fill_settles_both_sides_once_and_releases_the_terminal_remainder() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        deposit(&mut state, 8, BASE, 10, 2);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        place_sell(&mut state, 200, 901, 8, 100, 10);

        let fill = settle(&mut state, (1, 1, 10, 0), 100, 200, 100, 10, 0, 0);
        assert!(
            matches!(fill.outcome, LedgerOutcome::Settled { .. }),
            "{fill}"
        );
        assert_eq!(state.available(7, BASE), Fixed::from_units(10));
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(9_000));
        assert_eq!(state.available(8, QUOTE), Fixed::from_units(1_000));
        assert_eq!(state.held(7, QUOTE), Fixed::ZERO);
        assert_eq!(state.held(8, BASE), Fixed::ZERO);
        assert_eq!(state.order(100).unwrap().state, OrderState::Filled);
        assert_eq!(state.order(200).unwrap().state, OrderState::Filled);
        assert_eq!(
            state.order(100).unwrap().filled_volume,
            Fixed::from_units(10)
        );
        assert!(!state.holds().contains_key(&1_100));
        state.validate().unwrap();

        let duplicate = settle(&mut state, (1, 1, 10, 0), 100, 200, 100, 10, 0, 0);
        assert!(matches!(duplicate.outcome, LedgerOutcome::Settled { .. }));
        assert_eq!(state.available(7, BASE), Fixed::from_units(10));
        assert_eq!(state.available(8, QUOTE), Fixed::from_units(1_000));

        let replay = place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        assert_eq!(intent_state(&replay), OrderState::Filled);
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(9_000));

        let conflicting = settle(&mut state, (1, 1, 10, 0), 100, 200, 100, 9, 0, 0);
        assert_eq!(
            conflicting.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::DuplicateEvent
            }
        );
        state.validate().unwrap();
    }

    #[test]
    fn partial_fills_consume_the_hold_and_release_at_the_better_price() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        deposit(&mut state, 8, BASE, 10, 2);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        place_sell(&mut state, 200, 901, 8, 100, 10);

        settle(&mut state, (1, 1, 11, 0), 100, 200, 100, 4, 0, 0);
        assert_eq!(state.order(100).unwrap().state, OrderState::PartiallyFilled);
        assert_eq!(
            state.order(100).unwrap().filled_volume,
            Fixed::from_units(4)
        );
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(600));
        assert_eq!(state.order(200).unwrap().state, OrderState::PartiallyFilled);
        assert_eq!(state.held(8, BASE), Fixed::from_units(6));
        state.validate().unwrap();

        settle(&mut state, (1, 1, 12, 0), 100, 200, 90, 6, 0, 0);
        assert_eq!(state.order(100).unwrap().state, OrderState::Filled);
        assert_eq!(state.order(200).unwrap().state, OrderState::Filled);
        assert_eq!(state.available(7, BASE), Fixed::from_units(10));
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(9_060));
        assert_eq!(state.available(8, QUOTE), Fixed::from_units(940));
        assert_eq!(state.held(7, QUOTE), Fixed::ZERO);
        state.validate().unwrap();
    }

    #[test]
    fn a_fill_above_the_protection_price_tops_up_from_available() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        deposit(&mut state, 8, BASE, 10, 2);
        // A market buy reserved at 100 for 10 units; the book moved to 110.
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        place_sell(&mut state, 200, 901, 8, 100, 10);

        settle(&mut state, (1, 1, 21, 0), 100, 200, 100, 4, 0, 0);
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(600));

        let fill = settle(&mut state, (1, 1, 21, 1), 100, 200, 110, 6, 0, 0);
        assert!(fill.is_ok(), "{fill}");
        assert_eq!(state.order(100).unwrap().state, OrderState::Filled);
        assert_eq!(state.order(200).unwrap().state, OrderState::Filled);
        // 1,000 reserved + 60 topped up, all spent; the rest stays available.
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(8_940));
        assert_eq!(state.held(7, QUOTE), Fixed::ZERO);
        assert_eq!(state.available(7, BASE), Fixed::from_units(10));
        assert_eq!(state.available(8, QUOTE), Fixed::from_units(1_060));
        assert_eq!(state.held(8, BASE), Fixed::ZERO);
        state.validate().unwrap();
    }

    #[test]
    fn a_shortfall_without_available_balance_rejects_without_moving_value() {
        let mut state = LedgerState::default();
        // The whole quote balance is already in the hold.
        deposit(&mut state, 7, QUOTE, 1_000, 1);
        deposit(&mut state, 8, BASE, 10, 2);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        place_sell(&mut state, 200, 901, 8, 100, 10);

        settle(&mut state, (1, 1, 22, 0), 100, 200, 100, 4, 0, 0);
        let short = settle(&mut state, (1, 1, 22, 1), 100, 200, 110, 6, 0, 0);
        assert_eq!(
            short.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::InsufficientHold
            }
        );
        assert_eq!(state.order(100).unwrap().state, OrderState::PartiallyFilled);
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(600));
        assert_eq!(state.available(7, QUOTE), Fixed::ZERO);
        assert_eq!(state.held(8, BASE), Fixed::from_units(6));
        state.validate().unwrap();
    }

    #[test]
    fn bind_after_fill_and_repeated_terminal_commands_are_idempotent() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        deposit(&mut state, 8, BASE, 10, 2);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        place_sell(&mut state, 200, 901, 8, 100, 10);
        settle(&mut state, (1, 1, 20, 0), 100, 200, 100, 10, 0, 0);

        // The engine write response can arrive after the fill event.
        let bound = state.apply(&LedgerCommand::BindOrder {
            order_id: 100,
            engine_id: 7,
            engine_sequence: 55,
        });
        assert_eq!(intent_state(&bound), OrderState::Filled);
        assert_eq!(state.order(100).unwrap().engine_sequence, Some(55));
        assert_eq!(state.order_view(100).unwrap().submit, OutboxState::Done);

        let repeated = state.apply(&LedgerCommand::BindOrder {
            order_id: 100,
            engine_id: 7,
            engine_sequence: 55,
        });
        assert_eq!(intent_state(&repeated), OrderState::Filled);

        // A different terminal transition is a conflict, not a silent rewrite.
        let conflict = state.apply(&LedgerCommand::CancelOrder { order_id: 100 });
        assert_eq!(
            conflict.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::OrderTerminal
            }
        );
        assert_eq!(state.order(100).unwrap().state, OrderState::Filled);
        state.validate().unwrap();
    }

    #[test]
    fn amend_after_partial_fill_uses_open_volume() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        deposit(&mut state, 8, BASE, 10, 2);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        place_sell(&mut state, 200, 901, 8, 100, 10);
        settle(&mut state, (1, 1, 18, 0), 100, 200, 100, 4, 0, 0);
        assert_eq!(state.order(100).unwrap().volume, Fixed::from_units(10));
        assert_eq!(
            state.order(100).unwrap().filled_volume,
            Fixed::from_units(4)
        );
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(600));

        // The new volume is the new open volume (6), not a new total.
        state.apply(&LedgerCommand::AmendIntent {
            order_id: 100,
            new_price: Fixed::from_units(100),
            new_volume: Fixed::from_units(6),
            new_hold_amount: Fixed::from_units(600),
        });
        state.apply(&LedgerCommand::ConfirmAmend { order_id: 100 });
        let order = state.order(100).unwrap();
        assert_eq!(order.volume, Fixed::from_units(10));
        assert_eq!(order.open_volume(), Fixed::from_units(6));
        assert_eq!(order.hold_amount, Fixed::from_units(600));
        state.validate().unwrap();

        settle(&mut state, (1, 1, 19, 0), 100, 200, 100, 6, 0, 0);
        assert_eq!(state.order(100).unwrap().state, OrderState::Filled);
        assert_eq!(state.available(7, BASE), Fixed::from_units(10));
        state.validate().unwrap();
    }

    #[test]
    fn fill_dedupe_is_scoped_by_target_for_engine_events() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        deposit(&mut state, 8, BASE, 10, 2);
        deposit(&mut state, 9, QUOTE, 10_000, 3);
        deposit(&mut state, 10, BASE, 10, 4);
        let place = |state: &mut LedgerState,
                     order_id: OrderId,
                     key: ClientKey,
                     user: UserId,
                     target: TargetId,
                     side: OrderSide,
                     price: i128,
                     volume: i128,
                     hold_asset: AssetId,
                     hold_amount: i128| {
            let response = state.apply(&LedgerCommand::PlaceIntent {
                order_id,
                client_key: key,
                user,
                target,
                side,
                base_asset: BASE,
                quote_asset: QUOTE,
                price: Fixed::from_units(price),
                volume: Fixed::from_units(volume),
                hold_id: order_id + 1_000,
                hold_asset,
                hold_amount: Fixed::from_units(hold_amount),
                engine_order: engine_order(side, price, volume),
            });
            assert!(response.is_ok(), "{response}");
        };
        // Two spot targets share engine_id 0 and the same engine event id.
        place(
            &mut state,
            100,
            900,
            7,
            1,
            OrderSide::Buy,
            100,
            1,
            QUOTE,
            100,
        );
        place(&mut state, 200, 901, 8, 1, OrderSide::Sell, 100, 1, BASE, 1);
        place(
            &mut state,
            300,
            902,
            9,
            6,
            OrderSide::Buy,
            110,
            1,
            QUOTE,
            110,
        );
        place(
            &mut state,
            400,
            903,
            10,
            6,
            OrderSide::Sell,
            110,
            1,
            BASE,
            1,
        );
        for (order_id, sequence) in [(100, 86), (200, 85), (300, 86), (400, 85)] {
            let response = state.apply(&LedgerCommand::BindOrder {
                order_id,
                engine_id: 0,
                engine_sequence: sequence,
            });
            assert!(response.is_ok(), "{response}");
        }
        let fill = |sequence: u64, maker: u64, price: i128, volume: i128| EngineEvent {
            event_id: EventId {
                log_index: 74,
                ordinal: 0,
            },
            kind: EngineEventKind::Fill,
            order_sequence: sequence,
            counterparty_sequence: Some(maker),
            previous_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::from_units(price),
            volume: Fixed::from_units(volume),
            notional: Fixed::from_units(price * volume),
            taker_fee: Fixed::ZERO,
            taker_fee_leg: FeeLeg::Quote,
            maker_fee: Fixed::ZERO,
            maker_fee_leg: FeeLeg::Quote,
        };
        let target1 = state.apply(&LedgerCommand::ApplyEngineEvents {
            target: 1,
            engine_id: 0,
            events: vec![fill(86, 85, 100, 1)],
        });
        assert!(
            matches!(
                target1.outcome,
                LedgerOutcome::Ingested {
                    applied: 1,
                    skipped: 0,
                    ..
                }
            ),
            "{target1:?}"
        );
        let target6_event = fill(86, 85, 110, 1);
        let target6 = state.apply(&LedgerCommand::ApplyEngineEvents {
            target: 6,
            engine_id: 0,
            events: vec![target6_event],
        });
        assert!(
            matches!(
                target6.outcome,
                LedgerOutcome::Ingested {
                    applied: 1,
                    skipped: 0,
                    ..
                }
            ),
            "cross-target fill collided with target 1: {target6:?}"
        );
        assert_eq!(
            state.order(100).unwrap().state,
            OrderState::Filled,
            "target 1 fill"
        );
        assert_eq!(
            state.order(300).unwrap().state,
            OrderState::Filled,
            "target 6 fill"
        );
        assert!(state.seen_fills.contains_key(&(1, 0, 74, 0)));
        assert!(state.seen_fills.contains_key(&(6, 0, 74, 0)));
        assert_eq!(state.seen_fills.len(), 2);
        state.validate().unwrap();

        // Replaying the same target's committed page stays idempotent.
        let replay = state.apply(&LedgerCommand::ApplyEngineEvents {
            target: 6,
            engine_id: 0,
            events: vec![target6_event],
        });
        assert!(
            matches!(
                replay.outcome,
                LedgerOutcome::Ingested {
                    applied: 0,
                    skipped: 1,
                    ..
                }
            ),
            "{replay:?}"
        );

        // Direct settlement is idempotent for the same target/payload and
        // conflicts only on a different payload for that same scoped key.
        let direct = state.apply(&LedgerCommand::SettleFill {
            event: (6, 0, 74, 0),
            taker_order: 300,
            maker_order: 400,
            price: Fixed::from_units(110),
            volume: Fixed::from_units(1),
            notional: Fixed::from_units(110),
            taker_fee: Fixed::ZERO,
            taker_fee_asset: QUOTE,
            maker_fee: Fixed::ZERO,
            maker_fee_asset: QUOTE,
        });
        assert!(
            matches!(direct.outcome, LedgerOutcome::Settled { .. }),
            "{direct:?}"
        );
        let conflicting = state.apply(&LedgerCommand::SettleFill {
            event: (6, 0, 74, 0),
            taker_order: 300,
            maker_order: 400,
            price: Fixed::from_units(111),
            volume: Fixed::from_units(1),
            notional: Fixed::from_units(111),
            taker_fee: Fixed::ZERO,
            taker_fee_asset: QUOTE,
            maker_fee: Fixed::ZERO,
            maker_fee_asset: QUOTE,
        });
        assert_eq!(
            conflicting.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::DuplicateEvent
            }
        );
    }

    #[test]
    fn spot_posting_dedupe_is_scoped_by_target() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        deposit(&mut state, 9, QUOTE, 10_000, 2);
        for (order_id, user, target, price, hold_id) in
            [(100, 7, 1, 100, 1_100), (300, 9, 6, 200, 1_300)]
        {
            let response = state.apply(&LedgerCommand::PlaceIntent {
                order_id,
                client_key: order_id,
                user,
                target,
                side: OrderSide::Buy,
                base_asset: BASE,
                quote_asset: QUOTE,
                price: Fixed::from_units(price),
                volume: Fixed::from_units(1),
                hold_id,
                hold_asset: QUOTE,
                hold_amount: Fixed::from_units(price),
                engine_order: engine_order(OrderSide::Buy, price, 1),
            });
            assert!(response.is_ok(), "{response}");
            let bind = state.apply(&LedgerCommand::BindOrder {
                order_id,
                engine_id: 0,
                engine_sequence: 10,
            });
            assert!(bind.is_ok(), "{bind}");
        }
        let posting = |price: i128| SpotPosting {
            event_id: EventId {
                log_index: 75,
                ordinal: 0,
            },
            kind: EngineEventKind::Fill,
            order_sequence: 10,
            counterparty_sequence: Some(20),
            previous_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::from_units(price),
            volume: Fixed::from_units(1),
            notional: Fixed::from_units(price),
            fee: Fixed::ZERO,
            fee_leg: FeeLeg::Quote,
            role: PostingRole::Taker,
        };
        let first = state.apply(&LedgerCommand::ApplySpotPostings {
            target: 1,
            engine_id: 0,
            cursor: EventId {
                log_index: 75,
                ordinal: 0,
            },
            postings: vec![posting(100)],
        });
        assert!(
            matches!(
                first.outcome,
                LedgerOutcome::PostingsIngested {
                    applied: 1,
                    skipped: 0,
                    ..
                }
            ),
            "{first:?}"
        );
        let second = state.apply(&LedgerCommand::ApplySpotPostings {
            target: 6,
            engine_id: 0,
            cursor: EventId {
                log_index: 75,
                ordinal: 0,
            },
            postings: vec![posting(200)],
        });
        assert!(
            matches!(
                second.outcome,
                LedgerOutcome::PostingsIngested {
                    applied: 1,
                    skipped: 0,
                    ..
                }
            ),
            "cross-target posting collided with target 1: {second:?}"
        );
        assert!(state.seen_fills.contains_key(&(1, 0, 75, 0)));
        assert!(state.seen_fills.contains_key(&(6, 0, 75, 0)));
        assert_eq!(state.seen_fills.len(), 2);
        assert_eq!(state.order(100).unwrap().state, OrderState::Filled);
        assert_eq!(state.order(300).unwrap().state, OrderState::Filled);
        state.validate().unwrap();

        let replay = state.apply(&LedgerCommand::ApplySpotPostings {
            target: 1,
            engine_id: 0,
            cursor: EventId {
                log_index: 75,
                ordinal: 0,
            },
            postings: vec![posting(100)],
        });
        assert!(
            matches!(
                replay.outcome,
                LedgerOutcome::PostingsIngested {
                    applied: 0,
                    skipped: 1,
                    ..
                }
            ),
            "{replay:?}"
        );
    }

    #[test]
    fn fill_fees_are_posted_to_the_fee_account() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        deposit(&mut state, 8, BASE, 10, 2);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_001);
        place_sell(&mut state, 200, 901, 8, 100, 10);

        settle(&mut state, (1, 1, 13, 0), 100, 200, 100, 10, 1, 0);
        assert_eq!(state.available(7, BASE), Fixed::from_units(10));
        assert_eq!(state.available(8, QUOTE), Fixed::from_units(1_000));
        assert_eq!(
            state.balance(AccountOwner::Fee, QUOTE, Bucket::Available),
            Fixed::from_units(1)
        );
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(8_999));
        state.validate().unwrap();
    }

    #[test]
    fn invalid_fills_are_rejected_without_moving_value() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        deposit(&mut state, 8, BASE, 10, 2);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        place_sell(&mut state, 200, 901, 8, 100, 10);

        let over = settle(&mut state, (1, 1, 14, 0), 100, 200, 100, 11, 0, 0);
        assert_eq!(
            over.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::FillExceedsOrder
            }
        );
        let wrong_notional = state.apply(&LedgerCommand::SettleFill {
            event: (1, 1, 15, 0),
            taker_order: 100,
            maker_order: 200,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::from_units(99),
            taker_fee: Fixed::ZERO,
            taker_fee_asset: QUOTE,
            maker_fee: Fixed::ZERO,
            maker_fee_asset: QUOTE,
        });
        assert_eq!(
            wrong_notional.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::InvalidFill
            }
        );
        let unknown = settle(&mut state, (1, 1, 16, 0), 100, 999, 100, 1, 0, 0);
        assert_eq!(
            unknown.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::OrderNotFound
            }
        );
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(1_000));
        assert_eq!(state.held(8, BASE), Fixed::from_units(10));
        state.validate().unwrap();
    }

    #[test]
    fn partial_fill_survives_a_rejected_or_superseded_amend() {
        for volume in [5, 20] {
            for command in [
                LedgerCommand::RejectAmend { order_id: 100 },
                LedgerCommand::CancelIntent { order_id: 100 },
            ] {
                let mut state = LedgerState::default();
                deposit(&mut state, 7, QUOTE, 10_000, 1);
                deposit(&mut state, 8, BASE, 10, 2);
                place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
                place_sell(&mut state, 200, 901, 8, 100, 10);
                bind(&mut state, 100, 7, 10);
                bind(&mut state, 200, 7, 20);
                assert!(
                    state
                        .apply(&LedgerCommand::AmendIntent {
                            order_id: 100,
                            new_price: Fixed::from_units(100),
                            new_volume: Fixed::from_units(volume),
                            new_hold_amount: Fixed::from_units(100 * volume),
                        })
                        .is_ok()
                );
                assert!(
                    apply_events(&mut state, vec![engine_fill(1, 0, 10, 20, 100, 1, 0, 0)]).is_ok()
                );
                assert!(state.apply(&command).is_ok());
                state.validate().unwrap();

                let bytes = postcard::to_allocvec(&state.canonical()).unwrap();
                let restored = LedgerState::from_canonical(postcard::from_bytes(&bytes).unwrap());
                restored.validate().unwrap();
                let order = restored.order(100).unwrap();
                assert_eq!(order.open_volume(), Fixed::from_units(9));
                assert_eq!(order.hold_amount, Fixed::from_units(900));
                assert_eq!(restored.held(7, QUOTE), order.hold_amount);
                assert_eq!(restored.available(7, QUOTE), Fixed::from_units(9_000));
                assert!(order.pending_amend.is_none());
            }
        }
    }

    #[test]
    fn fill_during_pending_amend_applies_old_terms() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        deposit(&mut state, 8, BASE, 10, 2);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        place_sell(&mut state, 200, 901, 8, 100, 10);
        bind(&mut state, 100, 7, 10);
        bind(&mut state, 200, 7, 20);
        state.apply(&LedgerCommand::AmendIntent {
            order_id: 100,
            new_price: Fixed::from_units(101),
            new_volume: Fixed::from_units(20),
            new_hold_amount: Fixed::from_units(2_020),
        });
        let fill = apply_events(&mut state, vec![engine_fill(1, 0, 10, 20, 100, 1, 0, 0)]);
        assert!(
            matches!(fill.outcome, LedgerOutcome::Ingested { applied: 1, .. }),
            "{fill}"
        );
        let order = state.order(100).unwrap();
        assert_eq!(order.filled_volume, Fixed::from_units(1));
        assert_eq!(order.volume, Fixed::from_units(10));
        assert_eq!(order.price, Fixed::from_units(100));
        assert!(order.pending_amend.is_some());
        // The later Amended event confirms the new open volume on top of the
        // fill that was ordered before it.
        let amended = amended(2, 10, 10, 101, 20);
        assert!(apply_events(&mut state, vec![amended]).is_ok());
        let order = state.order(100).unwrap();
        assert_eq!(order.price, Fixed::from_units(101));
        assert_eq!(order.volume, Fixed::from_units(21));
        assert_eq!(order.open_volume(), Fixed::from_units(20));
        assert!(order.pending_amend.is_none());
        state.validate().unwrap();
    }

    fn bind(state: &mut LedgerState, order: OrderId, engine_id: u64, sequence: u64) {
        let response = state.apply(&LedgerCommand::BindOrder {
            order_id: order,
            engine_id,
            engine_sequence: sequence,
        });
        assert!(response.is_ok(), "{response}");
    }

    #[allow(clippy::too_many_arguments)]
    fn engine_fill(
        log_index: u64,
        ordinal: u32,
        taker_sequence: u64,
        maker_sequence: u64,
        price: i128,
        volume: i128,
        taker_fee: i128,
        maker_fee: i128,
    ) -> EngineEvent {
        EngineEvent {
            event_id: EventId { log_index, ordinal },
            kind: EngineEventKind::Fill,
            order_sequence: taker_sequence,
            counterparty_sequence: Some(maker_sequence),
            previous_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::from_units(price),
            volume: Fixed::from_units(volume),
            notional: Fixed::from_units(price * volume),
            taker_fee: Fixed::from_units(taker_fee),
            taker_fee_leg: FeeLeg::Quote,
            maker_fee: Fixed::from_units(maker_fee),
            maker_fee_leg: FeeLeg::Quote,
        }
    }

    fn amended(
        log_index: u64,
        previous_sequence: u64,
        order_sequence: u64,
        price: i128,
        volume: i128,
    ) -> EngineEvent {
        EngineEvent {
            event_id: EventId {
                log_index,
                ordinal: 0,
            },
            kind: EngineEventKind::Amended,
            order_sequence,
            counterparty_sequence: None,
            previous_sequence: Some(previous_sequence),
            side: OrderSide::Buy,
            price: Fixed::from_units(price),
            volume: Fixed::from_units(volume),
            notional: Fixed::ZERO,
            taker_fee: Fixed::ZERO,
            taker_fee_leg: FeeLeg::Quote,
            maker_fee: Fixed::ZERO,
            maker_fee_leg: FeeLeg::Quote,
        }
    }

    fn apply_events(state: &mut LedgerState, events: Vec<EngineEvent>) -> LedgerResponse {
        state.apply(&LedgerCommand::ApplyEngineEvents {
            target: 1,
            engine_id: 7,
            events,
        })
    }

    #[test]
    fn bind_indexes_sequences_and_rejects_conflicts() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        deposit(&mut state, 8, BASE, 10, 2);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        place_sell(&mut state, 200, 901, 8, 100, 10);
        bind(&mut state, 100, 7, 10);
        bind(&mut state, 200, 7, 20);
        assert_eq!(state.order_by_sequence(1, 10).unwrap().id, 100);
        assert_eq!(state.order_by_sequence(1, 20).unwrap().id, 200);
        state.validate().unwrap();

        // Reusing a sequence for another order is a conflict.
        place_buy(&mut state, 300, 902, 7, 100, 1, 100);
        let conflict = state.apply(&LedgerCommand::BindOrder {
            order_id: 300,
            engine_id: 7,
            engine_sequence: 10,
        });
        assert_eq!(
            conflict.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::SequenceAlreadyBound
            }
        );

        // A rebind moves the mapping and leaves the old sequence free.
        bind(&mut state, 100, 7, 11);
        assert!(state.order_by_sequence(1, 10).is_none());
        assert_eq!(state.order_by_sequence(1, 11).unwrap().id, 100);
        state.validate().unwrap();
    }

    #[test]
    fn bind_rejects_terminal_intents_and_replaces_terminal_sequence_mappings() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 1, 100);
        bind(&mut state, 100, 7, 10);
        let cancelled = state.apply(&LedgerCommand::CancelOrder { order_id: 100 });
        assert!(cancelled.is_ok(), "{cancelled}");
        assert_eq!(state.order_by_sequence(1, 10).unwrap().id, 100);

        // A live ledger order can take over a sequence whose previous mapping
        // belongs to an already-terminal intent. The terminal intent's stale
        // sequence field is detached so the index stays consistent.
        place_buy(&mut state, 101, 901, 7, 100, 1, 100);
        bind(&mut state, 101, 7, 10);
        assert_eq!(state.order(100).unwrap().engine_sequence, None);
        assert_eq!(state.order_by_sequence(1, 10).unwrap().id, 101);
        state.validate().unwrap();

        // A terminal intent with no prior engine sequence must never be bound
        // by a recovered stale submission.
        place_buy(&mut state, 102, 902, 7, 100, 1, 100);
        let cancelled = state.apply(&LedgerCommand::CancelOrder { order_id: 102 });
        assert!(cancelled.is_ok(), "{cancelled}");
        let stale = state.apply(&LedgerCommand::BindOrder {
            order_id: 102,
            engine_id: 7,
            engine_sequence: 11,
        });
        assert_eq!(
            stale.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::OrderTerminal
            }
        );
        assert_eq!(state.order(102).unwrap().engine_sequence, None);
        state.validate().unwrap();
    }

    #[test]
    fn reconcile_amend_confirms_terms_and_binds_the_observed_sequence() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        bind(&mut state, 100, 7, 10);
        let amend = state.apply(&LedgerCommand::AmendIntent {
            order_id: 100,
            new_price: Fixed::from_units(101),
            new_volume: Fixed::from_units(4),
            new_hold_amount: Fixed::from_units(404),
        });
        assert!(amend.is_ok(), "{amend:?}");
        let ack = state.apply(&LedgerCommand::AckAmendDispatch { order_id: 100 });
        assert!(ack.is_ok(), "{ack:?}");
        assert_eq!(
            state.order_view(100).unwrap().amend,
            Some(OutboxState::Done)
        );
        let awaiting = state.pending_amends(10);
        assert_eq!(awaiting.len(), 1, "{awaiting:?}");
        assert_eq!(awaiting[0].order.id, 100);
        assert!(awaiting[0].order.pending_amend.is_some());

        // The ordered Amended event never landed; the engine state observed
        // the move to sequence 11 and the dispatcher reconciles it directly.
        let response = state.apply(&LedgerCommand::ReconcileAmend {
            order_id: 100,
            engine_id: 7,
            engine_sequence: 11,
        });
        assert!(
            matches!(response.outcome, LedgerOutcome::Intent { .. }),
            "{response:?}"
        );
        let order = state.order(100).unwrap();
        assert_eq!(order.price, Fixed::from_units(101));
        assert_eq!(order.volume, Fixed::from_units(4));
        assert_eq!(order.pending_amend, None);
        assert_eq!(order.engine_sequence, Some(11));
        assert_eq!(order.hold_amount, Fixed::from_units(404));
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(404));
        assert!(state.order_by_sequence(1, 10).is_none());
        assert_eq!(state.order_by_sequence(1, 11).unwrap().id, 100);
        assert_eq!(
            state.order_view(100).unwrap().amend,
            Some(OutboxState::Done)
        );
        assert!(state.pending_amends(10).is_empty());
        state.validate().unwrap();
    }

    #[test]
    fn apply_engine_fill_advances_the_cursor_and_is_idempotent() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        deposit(&mut state, 8, BASE, 10, 2);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        place_sell(&mut state, 200, 901, 8, 100, 10);
        bind(&mut state, 100, 7, 10);
        bind(&mut state, 200, 7, 20);

        let event = engine_fill(5, 0, 10, 20, 100, 4, 0, 0);
        let first = apply_events(&mut state, vec![event]);
        assert!(matches!(
            first.outcome,
            LedgerOutcome::Ingested {
                applied: 1,
                skipped: 0,
                ..
            }
        ));
        assert_eq!(
            state.engine_cursor(1, 7),
            Some(EventId {
                log_index: 5,
                ordinal: 0
            })
        );
        assert_eq!(
            state.order(100).unwrap().filled_volume,
            Fixed::from_units(4)
        );

        // Replaying the same page is a no-op.
        let duplicate = apply_events(&mut state, vec![event]);
        assert!(matches!(
            duplicate.outcome,
            LedgerOutcome::Ingested {
                applied: 0,
                skipped: 1,
                ..
            }
        ));
        assert_eq!(
            state.order(100).unwrap().filled_volume,
            Fixed::from_units(4)
        );

        // An unknown maker does not advance the cursor or post anything.
        let unknown = engine_fill(6, 0, 10, 999, 100, 1, 0, 0);
        let rejected = apply_events(&mut state, vec![unknown]);
        assert_eq!(
            rejected.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::UnknownSequence
            }
        );
        assert_eq!(
            state.engine_cursor(1, 7),
            Some(EventId {
                log_index: 5,
                ordinal: 0
            })
        );
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(600));
        state.validate().unwrap();
    }

    #[test]
    fn cross_shard_postings_match_two_sided_fill_and_roll_back_invalid_pages() {
        let event = engine_fill(5, 0, 10, 20, 100, 4, 1, 2);

        let mut both = LedgerState::default();
        deposit(&mut both, 7, QUOTE, 10_000, 1);
        deposit(&mut both, 8, BASE, 10, 2);
        place_buy(&mut both, 100, 900, 7, 100, 10, 1_000);
        place_sell(&mut both, 200, 901, 8, 100, 10);
        bind(&mut both, 100, 7, 10);
        bind(&mut both, 200, 7, 20);
        let two_sided = apply_events(&mut both, vec![event]);
        assert!(
            matches!(
                two_sided.outcome,
                LedgerOutcome::Ingested {
                    applied: 1,
                    skipped: 0,
                    ..
                }
            ),
            "{two_sided:?}"
        );
        both.validate().unwrap();

        let mut buyer_shard = LedgerState::default();
        deposit(&mut buyer_shard, 7, QUOTE, 10_000, 1);
        place_buy(&mut buyer_shard, 100, 900, 7, 100, 10, 1_000);
        bind(&mut buyer_shard, 100, 7, 10);

        let mut seller_shard = LedgerState::default();
        deposit(&mut seller_shard, 8, BASE, 10, 2);
        place_sell(&mut seller_shard, 200, 901, 8, 100, 10);
        bind(&mut seller_shard, 200, 7, 20);

        let taker = SpotPosting {
            event_id: event.event_id,
            kind: EngineEventKind::Fill,
            order_sequence: 10,
            counterparty_sequence: Some(20),
            previous_sequence: None,
            side: OrderSide::Buy,
            price: event.price,
            volume: event.volume,
            notional: event.notional,
            fee: event.taker_fee,
            fee_leg: event.taker_fee_leg,
            role: PostingRole::Taker,
        };
        let maker = SpotPosting {
            order_sequence: 20,
            side: OrderSide::Buy,
            fee: event.maker_fee,
            fee_leg: event.maker_fee_leg,
            role: PostingRole::Maker,
            ..taker
        };
        let apply_postings = |state: &mut LedgerState, postings: Vec<SpotPosting>| {
            state.apply(&LedgerCommand::ApplySpotPostings {
                target: 1,
                engine_id: 7,
                cursor: event.event_id,
                postings,
            })
        };

        let buyer_result = apply_postings(&mut buyer_shard, vec![taker]);
        assert!(
            matches!(
                buyer_result.outcome,
                LedgerOutcome::PostingsIngested {
                    applied: 1,
                    skipped: 0,
                    ..
                }
            ),
            "{buyer_result:?}"
        );
        let seller_result = apply_postings(&mut seller_shard, vec![maker]);
        assert!(
            matches!(
                seller_result.outcome,
                LedgerOutcome::PostingsIngested {
                    applied: 1,
                    skipped: 0,
                    ..
                }
            ),
            "{seller_result:?}"
        );
        buyer_shard.validate().unwrap();
        seller_shard.validate().unwrap();

        for user in [7, 8] {
            for asset in [BASE, QUOTE] {
                assert_eq!(
                    buyer_shard.available(user, asset) + seller_shard.available(user, asset),
                    both.available(user, asset)
                );
                assert_eq!(
                    buyer_shard.held(user, asset) + seller_shard.held(user, asset),
                    both.held(user, asset)
                );
            }
        }
        for asset in [BASE, QUOTE] {
            assert_eq!(
                buyer_shard.balance(AccountOwner::Fee, asset, Bucket::Available)
                    + seller_shard.balance(AccountOwner::Fee, asset, Bucket::Available),
                both.balance(AccountOwner::Fee, asset, Bucket::Available)
            );
            assert_eq!(
                buyer_shard.balance(AccountOwner::Clearing, asset, Bucket::Available)
                    + seller_shard.balance(AccountOwner::Clearing, asset, Bucket::Available),
                Fixed::ZERO
            );
        }
        assert_eq!(buyer_shard.engine_cursor(1, 7), Some(event.event_id));
        assert_eq!(seller_shard.engine_cursor(1, 7), Some(event.event_id));

        // Replaying the same posting is a skipped no-op.
        let replay = apply_postings(&mut buyer_shard, vec![taker]);
        assert!(
            matches!(
                replay.outcome,
                LedgerOutcome::PostingsIngested {
                    applied: 0,
                    skipped: 1,
                    ..
                }
            ),
            "{replay:?}"
        );

        // A router retry replays every command of the page. An earlier
        // non-empty posting batch carries its own cursor behind the shard's
        // page-boundary cursor; it is a skipped replay, not out-of-order, and
        // must not move the persisted cursor backwards.
        let page_cursor = EventId {
            log_index: 6,
            ordinal: 0,
        };
        let advance = buyer_shard.apply(&LedgerCommand::ApplySpotPostings {
            target: 1,
            engine_id: 7,
            cursor: page_cursor,
            postings: Vec::new(),
        });
        assert_eq!(
            advance.outcome,
            LedgerOutcome::PostingsIngested {
                applied: 0,
                skipped: 0,
                cursor: page_cursor,
            }
        );
        let stale = apply_postings(&mut buyer_shard, vec![taker]);
        assert_eq!(
            stale.outcome,
            LedgerOutcome::PostingsIngested {
                applied: 0,
                skipped: 1,
                cursor: page_cursor,
            }
        );
        assert_eq!(buyer_shard.engine_cursor(1, 7), Some(page_cursor));
        buyer_shard.validate().unwrap();

        // Two postings that each fit the open volume, but together overfill,
        // reject atomically and leave the cursor and order unchanged.
        let mut rollback = LedgerState::default();
        deposit(&mut rollback, 7, QUOTE, 10_000, 1);
        place_buy(&mut rollback, 100, 900, 7, 100, 10, 1_000);
        bind(&mut rollback, 100, 7, 10);
        let first = SpotPosting {
            event_id: EventId {
                log_index: 6,
                ordinal: 0,
            },
            volume: Fixed::from_units(6),
            notional: Fixed::from_units(600),
            fee: Fixed::ZERO,
            ..taker
        };
        let second = SpotPosting {
            event_id: EventId {
                log_index: 7,
                ordinal: 0,
            },
            volume: Fixed::from_units(6),
            notional: Fixed::from_units(600),
            fee: Fixed::ZERO,
            ..taker
        };
        let rejected = rollback.apply(&LedgerCommand::ApplySpotPostings {
            target: 1,
            engine_id: 7,
            cursor: EventId {
                log_index: 7,
                ordinal: 0,
            },
            postings: vec![first, second],
        });
        assert_eq!(
            rejected.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::InvalidFill
            }
        );
        assert_eq!(rollback.engine_cursor(1, 7), None);
        assert_eq!(rollback.order(100).unwrap().filled_volume, Fixed::ZERO);
        assert_eq!(rollback.held(7, QUOTE), Fixed::from_units(1_000));
        rollback.validate().unwrap();
    }

    #[test]
    fn amended_event_resolves_by_the_new_sequence_after_inline_bind() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        bind(&mut state, 100, 7, 10);
        let reserved = state.apply(&LedgerCommand::AmendIntent {
            order_id: 100,
            new_price: Fixed::from_units(101),
            new_volume: Fixed::from_units(10),
            new_hold_amount: Fixed::from_units(1_010),
        });
        assert!(reserved.is_ok(), "{reserved:?}");
        // The inline BFF path confirms and moves the sequence before the
        // ingestor sees the event.
        let confirmed = state.apply(&LedgerCommand::ConfirmAmend { order_id: 100 });
        assert!(confirmed.is_ok(), "{confirmed:?}");
        let rebound = state.apply(&LedgerCommand::BindOrder {
            order_id: 100,
            engine_id: 7,
            engine_sequence: 11,
        });
        assert!(rebound.is_ok(), "{rebound:?}");
        assert!(state.order_by_sequence(1, 10).is_none());

        let amended = EngineEvent {
            event_id: EventId {
                log_index: 1,
                ordinal: 0,
            },
            kind: EngineEventKind::Amended,
            order_sequence: 11,
            counterparty_sequence: None,
            previous_sequence: Some(10),
            side: OrderSide::Buy,
            price: Fixed::from_units(101),
            volume: Fixed::from_units(10),
            notional: Fixed::ZERO,
            taker_fee: Fixed::ZERO,
            taker_fee_leg: FeeLeg::Quote,
            maker_fee: Fixed::ZERO,
            maker_fee_leg: FeeLeg::Quote,
        };
        let response = apply_events(&mut state, vec![amended]);
        assert!(
            matches!(
                response.outcome,
                LedgerOutcome::Ingested {
                    applied: 1,
                    skipped: 0,
                    ..
                }
            ),
            "{response:?}"
        );
        let order = state.order(100).unwrap();
        assert_eq!(order.price, Fixed::from_units(101));
        assert_eq!(order.engine_sequence, Some(11));
        assert_eq!(order.hold_amount, Fixed::from_units(1_010));
        state.validate().unwrap();
    }

    #[test]
    fn rapid_same_sequence_amends_ingest_after_confirm_without_closing() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        bind(&mut state, 100, 7, 10);
        // Same-price reductions keep the resting sequence, so every amend
        // event resolves to the same order and the stale ones must not be
        // mistaken for a mismatch after a later confirm.
        for volume in [8, 6] {
            let reserved = state.apply(&LedgerCommand::AmendIntent {
                order_id: 100,
                new_price: Fixed::from_units(100),
                new_volume: Fixed::from_units(volume),
                new_hold_amount: Fixed::from_units(volume * 100),
            });
            assert!(reserved.is_ok(), "{reserved:?}");
            let confirmed = state.apply(&LedgerCommand::ConfirmAmend { order_id: 100 });
            assert!(confirmed.is_ok(), "{confirmed:?}");
            // The dispatcher and ingestor may both confirm.
            let duplicate = state.apply(&LedgerCommand::ConfirmAmend { order_id: 100 });
            assert!(duplicate.is_ok(), "{duplicate:?}");
        }
        let response = apply_events(
            &mut state,
            vec![amended(1, 10, 10, 100, 8), amended(2, 10, 10, 100, 6)],
        );
        assert!(
            matches!(
                response.outcome,
                LedgerOutcome::Ingested {
                    applied: 2,
                    skipped: 0,
                    ..
                }
            ),
            "{response:?}"
        );
        let order = state.order(100).unwrap();
        assert_eq!(order.price, Fixed::from_units(100));
        assert_eq!(order.volume, Fixed::from_units(6));
        assert_eq!(order.pending_amend, None);
        assert_eq!(order.engine_sequence, Some(10));
        assert_eq!(
            state.order_view(100).unwrap().amend,
            Some(OutboxState::Done)
        );
        assert!(!state.target_status().get(&1).is_some_and(|s| s.close_only));
        assert_eq!(
            state.engine_cursor(1, 7).map(|cursor| cursor.log_index),
            Some(2)
        );
        state.validate().unwrap();
    }

    #[test]
    fn stale_amend_event_does_not_drop_a_newer_pending_amend() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        bind(&mut state, 100, 7, 10);
        // First reduction is confirmed before either event is ingested; the
        // second reduction is still pending when the stale first event
        // arrives.
        let first = state.apply(&LedgerCommand::AmendIntent {
            order_id: 100,
            new_price: Fixed::from_units(100),
            new_volume: Fixed::from_units(8),
            new_hold_amount: Fixed::from_units(800),
        });
        assert!(first.is_ok(), "{first:?}");
        assert!(
            state
                .apply(&LedgerCommand::ConfirmAmend { order_id: 100 })
                .is_ok()
        );
        let second = state.apply(&LedgerCommand::AmendIntent {
            order_id: 100,
            new_price: Fixed::from_units(100),
            new_volume: Fixed::from_units(6),
            new_hold_amount: Fixed::from_units(600),
        });
        assert!(second.is_ok(), "{second:?}");

        let response = apply_events(
            &mut state,
            vec![amended(1, 10, 10, 100, 8), amended(2, 10, 10, 100, 6)],
        );
        assert!(
            matches!(
                response.outcome,
                LedgerOutcome::Ingested {
                    applied: 2,
                    skipped: 0,
                    ..
                }
            ),
            "{response:?}"
        );
        let order = state.order(100).unwrap();
        assert_eq!(order.volume, Fixed::from_units(6));
        assert_eq!(order.pending_amend, None);
        assert!(!state.target_status().get(&1).is_some_and(|s| s.close_only));
        state.validate().unwrap();
    }

    #[test]
    fn stale_amend_event_after_a_newer_confirmed_reprice_is_idempotent() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        bind(&mut state, 100, 7, 10);
        // A reprice moves 10 -> 11; a second reprice 11 -> 12 is confirmed
        // before the ingestor sees either event (and before the 12 bind).
        let first = state.apply(&LedgerCommand::AmendIntent {
            order_id: 100,
            new_price: Fixed::from_units(101),
            new_volume: Fixed::from_units(10),
            new_hold_amount: Fixed::from_units(1_010),
        });
        assert!(first.is_ok(), "{first:?}");
        assert!(
            state
                .apply(&LedgerCommand::ConfirmAmend { order_id: 100 })
                .is_ok()
        );
        bind(&mut state, 100, 7, 11);
        let second = state.apply(&LedgerCommand::AmendIntent {
            order_id: 100,
            new_price: Fixed::from_units(102),
            new_volume: Fixed::from_units(10),
            new_hold_amount: Fixed::from_units(1_020),
        });
        assert!(second.is_ok(), "{second:?}");
        assert!(
            state
                .apply(&LedgerCommand::ConfirmAmend { order_id: 100 })
                .is_ok()
        );

        let response = apply_events(
            &mut state,
            vec![amended(1, 10, 11, 101, 10), amended(2, 11, 12, 102, 10)],
        );
        assert!(
            matches!(
                response.outcome,
                LedgerOutcome::Ingested {
                    applied: 2,
                    skipped: 0,
                    ..
                }
            ),
            "{response:?}"
        );
        let order = state.order(100).unwrap();
        assert_eq!(order.price, Fixed::from_units(102));
        assert_eq!(order.engine_sequence, Some(12));
        assert_eq!(order.pending_amend, None);
        assert!(state.order_by_sequence(1, 11).is_none());
        assert_eq!(state.order_by_sequence(1, 12).unwrap().id, 100);
        assert!(!state.target_status().get(&1).is_some_and(|s| s.close_only));
        state.validate().unwrap();
    }

    #[test]
    fn unbound_amend_is_ignored_but_fill_still_blocks() {
        let mut state = LedgerState::default();
        let amended = EngineEvent {
            event_id: EventId {
                log_index: 1,
                ordinal: 0,
            },
            kind: EngineEventKind::Amended,
            order_sequence: 999,
            counterparty_sequence: None,
            previous_sequence: Some(998),
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::ZERO,
            taker_fee: Fixed::ZERO,
            taker_fee_leg: FeeLeg::Quote,
            maker_fee: Fixed::ZERO,
            maker_fee_leg: FeeLeg::Quote,
        };
        let response = apply_events(&mut state, vec![amended]);
        assert!(
            matches!(
                response.outcome,
                LedgerOutcome::Ingested {
                    applied: 1,
                    skipped: 0,
                    ..
                }
            ),
            "{response:?}"
        );

        let fill = EngineEvent {
            event_id: EventId {
                log_index: 2,
                ordinal: 0,
            },
            kind: EngineEventKind::Fill,
            order_sequence: 999,
            counterparty_sequence: Some(997),
            previous_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::from_units(100),
            taker_fee: Fixed::ZERO,
            taker_fee_leg: FeeLeg::Quote,
            maker_fee: Fixed::ZERO,
            maker_fee_leg: FeeLeg::Quote,
        };
        let response = apply_events(&mut state, vec![fill]);
        assert_eq!(
            response.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::UnknownSequence
            }
        );
        state.validate().unwrap();
    }

    #[test]
    fn engine_event_batch_rolls_back_every_touched_entry() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        deposit(&mut state, 8, BASE, 10, 2);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        place_sell(&mut state, 200, 901, 8, 100, 10);
        bind(&mut state, 100, 7, 10);
        bind(&mut state, 200, 7, 20);
        let before_seq = state.seq;
        let before_hash = state.state_hash().unwrap();

        let good = engine_fill(1, 0, 10, 20, 100, 4, 0, 0);
        let bad = engine_fill(2, 0, 999, 998, 100, 1, 0, 0);
        let response = apply_events(&mut state, vec![good, bad]);
        assert_eq!(
            response.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::UnknownSequence
            }
        );
        assert_eq!(state.seq, before_seq + 1);
        let after_seq = state.seq;
        state.seq = before_seq;
        assert_eq!(before_hash, state.state_hash().unwrap());
        state.seq = after_seq;
        assert!(state.journal.is_none(), "rollback must clear the undo log");
        state.validate().unwrap();

        let response = apply_events(&mut state, vec![engine_fill(1, 0, 10, 20, 100, 4, 0, 0)]);
        assert!(matches!(
            response.outcome,
            LedgerOutcome::Ingested { applied: 1, .. }
        ));
        assert!(state.journal.is_none(), "commit must clear the undo log");
        state.validate().unwrap();
    }

    #[test]
    fn rejected_cancel_keeps_the_order_open_and_clears_the_outbox() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        bind(&mut state, 100, 7, 10);
        let pending = state.apply(&LedgerCommand::CancelIntent { order_id: 100 });
        assert!(pending.is_ok());
        assert!(state.order(100).unwrap().cancel_pending);

        // The engine refused the cancel (for example a stale key); the live
        // order and its hold must survive, and the cancel outbox must not be
        // retried forever.
        let rejected = EngineEvent {
            event_id: EventId {
                log_index: 1,
                ordinal: 0,
            },
            kind: EngineEventKind::Rejected,
            order_sequence: 10,
            counterparty_sequence: None,
            previous_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(10),
            notional: Fixed::ZERO,
            taker_fee: Fixed::ZERO,
            taker_fee_leg: FeeLeg::Quote,
            maker_fee: Fixed::ZERO,
            maker_fee_leg: FeeLeg::Quote,
        };
        let response = apply_events(&mut state, vec![rejected]);
        assert!(
            matches!(
                response.outcome,
                LedgerOutcome::Ingested {
                    applied: 1,
                    skipped: 0,
                    ..
                }
            ),
            "{response:?}"
        );
        let order = state.order(100).unwrap();
        assert_eq!(order.state, OrderState::Open);
        assert!(!order.cancel_pending);
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(1_000));
        assert_eq!(
            state.order_view(100).unwrap().cancel,
            Some(OutboxState::Dead)
        );
        state.validate().unwrap();
    }

    #[test]
    fn stale_rejection_after_terminal_advances_the_cursor() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        bind(&mut state, 100, 7, 10);

        let cancelled = EngineEvent {
            event_id: EventId {
                log_index: 1,
                ordinal: 0,
            },
            kind: EngineEventKind::Cancelled,
            order_sequence: 10,
            counterparty_sequence: None,
            previous_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(10),
            notional: Fixed::ZERO,
            taker_fee: Fixed::ZERO,
            taker_fee_leg: FeeLeg::Quote,
            maker_fee: Fixed::ZERO,
            maker_fee_leg: FeeLeg::Quote,
        };
        let terminal = apply_events(&mut state, vec![cancelled]);
        assert!(matches!(
            terminal.outcome,
            LedgerOutcome::Ingested { applied: 1, .. }
        ));
        assert_eq!(state.order(100).unwrap().state, OrderState::Cancelled);

        // A duplicate cancel produced this rejection. It must not poison the
        // target: the cursor advances and the terminal state/hold stay put.
        let rejected = EngineEvent {
            event_id: EventId {
                log_index: 2,
                ordinal: 0,
            },
            kind: EngineEventKind::Rejected,
            order_sequence: 10,
            counterparty_sequence: None,
            previous_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(10),
            notional: Fixed::ZERO,
            taker_fee: Fixed::ZERO,
            taker_fee_leg: FeeLeg::Quote,
            maker_fee: Fixed::ZERO,
            maker_fee_leg: FeeLeg::Quote,
        };
        let stale = apply_events(&mut state, vec![rejected]);
        assert!(
            matches!(
                stale.outcome,
                LedgerOutcome::Ingested {
                    applied: 1,
                    skipped: 0,
                    ..
                }
            ),
            "{stale:?}"
        );
        assert_eq!(
            state.engine_cursor(1, 7),
            Some(EventId {
                log_index: 2,
                ordinal: 0
            })
        );
        assert_eq!(state.order(100).unwrap().state, OrderState::Cancelled);
        assert_eq!(state.held(7, QUOTE), Fixed::ZERO);
        state.validate().unwrap();
    }

    #[test]
    fn unbound_lifecycle_events_are_ignored_but_fills_still_block() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        bind(&mut state, 100, 7, 10);

        // A rejection for an order the ledger never bound has no postings.
        let rejected = EngineEvent {
            event_id: EventId {
                log_index: 1,
                ordinal: 0,
            },
            kind: EngineEventKind::Rejected,
            order_sequence: 999,
            counterparty_sequence: None,
            previous_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::ZERO,
            taker_fee: Fixed::ZERO,
            taker_fee_leg: FeeLeg::Quote,
            maker_fee: Fixed::ZERO,
            maker_fee_leg: FeeLeg::Quote,
        };
        let response = apply_events(&mut state, vec![rejected]);
        assert!(matches!(
            response.outcome,
            LedgerOutcome::Ingested {
                applied: 1,
                skipped: 0,
                ..
            }
        ));
        assert_eq!(
            state.engine_cursor(1, 7),
            Some(EventId {
                log_index: 1,
                ordinal: 0
            })
        );
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(1_000));

        // A cancellation for a legacy sequence the ledger never bound is also
        // a no-op and must advance the cursor.
        let cancelled = EngineEvent {
            event_id: EventId {
                log_index: 2,
                ordinal: 0,
            },
            kind: EngineEventKind::Cancelled,
            order_sequence: 999,
            counterparty_sequence: None,
            previous_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::ZERO,
            taker_fee: Fixed::ZERO,
            taker_fee_leg: FeeLeg::Quote,
            maker_fee: Fixed::ZERO,
            maker_fee_leg: FeeLeg::Quote,
        };
        let response = apply_events(&mut state, vec![cancelled]);
        assert!(matches!(
            response.outcome,
            LedgerOutcome::Ingested {
                applied: 1,
                skipped: 0,
                ..
            }
        ));
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(1_000));

        // A fill still needs both bound sequences; otherwise the page blocks.
        let fill = engine_fill(3, 0, 999, 10, 100, 1, 0, 0);
        let response = apply_events(&mut state, vec![fill]);
        assert_eq!(
            response.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::UnknownSequence
            }
        );
        assert_eq!(
            state.engine_cursor(1, 7),
            Some(EventId {
                log_index: 2,
                ordinal: 0
            })
        );
        state.validate().unwrap();
    }

    #[test]
    fn engine_lifecycle_events_release_holds_and_ignore_terminal_replays() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        bind(&mut state, 100, 7, 10);

        let rested = EngineEvent {
            event_id: EventId {
                log_index: 1,
                ordinal: 0,
            },
            kind: EngineEventKind::Rested,
            order_sequence: 10,
            counterparty_sequence: None,
            previous_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(10),
            notional: Fixed::ZERO,
            taker_fee: Fixed::ZERO,
            taker_fee_leg: FeeLeg::Quote,
            maker_fee: Fixed::ZERO,
            maker_fee_leg: FeeLeg::Quote,
        };
        assert!(apply_events(&mut state, vec![rested]).is_ok());
        assert_eq!(state.order(100).unwrap().state, OrderState::Open);

        let cancelled = EngineEvent {
            event_id: EventId {
                log_index: 2,
                ordinal: 0,
            },
            kind: EngineEventKind::Cancelled,
            ..rested
        };
        assert!(apply_events(&mut state, vec![cancelled]).is_ok());
        assert_eq!(state.order(100).unwrap().state, OrderState::Cancelled);
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(10_000));
        assert_eq!(state.held(7, QUOTE), Fixed::ZERO);
        state.validate().unwrap();

        // Replaying the terminal event after the cursor advanced is skipped.
        let replay = apply_events(&mut state, vec![cancelled]);
        assert!(matches!(
            replay.outcome,
            LedgerOutcome::Ingested {
                applied: 0,
                skipped: 1,
                ..
            }
        ));
        assert_eq!(state.order(100).unwrap().state, OrderState::Cancelled);
    }

    #[test]
    fn engine_amend_confirms_the_pending_terms_and_moves_the_sequence() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        bind(&mut state, 100, 7, 10);
        state.apply(&LedgerCommand::AmendIntent {
            order_id: 100,
            new_price: Fixed::from_units(101),
            new_volume: Fixed::from_units(20),
            new_hold_amount: Fixed::from_units(2_020),
        });

        let amended = EngineEvent {
            event_id: EventId {
                log_index: 3,
                ordinal: 0,
            },
            kind: EngineEventKind::Amended,
            order_sequence: 11,
            counterparty_sequence: None,
            previous_sequence: Some(10),
            side: OrderSide::Buy,
            price: Fixed::from_units(101),
            volume: Fixed::from_units(20),
            notional: Fixed::ZERO,
            taker_fee: Fixed::ZERO,
            taker_fee_leg: FeeLeg::Quote,
            maker_fee: Fixed::ZERO,
            maker_fee_leg: FeeLeg::Quote,
        };
        assert!(apply_events(&mut state, vec![amended]).is_ok());
        let order = state.order(100).unwrap();
        assert_eq!(order.price, Fixed::from_units(101));
        assert_eq!(order.volume, Fixed::from_units(20));
        assert_eq!(order.hold_amount, Fixed::from_units(2_020));
        assert_eq!(order.pending_amend, None);
        assert_eq!(order.engine_sequence, Some(11));
        assert!(state.order_by_sequence(1, 10).is_none());
        assert_eq!(state.order_by_sequence(1, 11).unwrap().id, 100);
        state.validate().unwrap();
    }

    #[test]
    fn fill_before_amend_event_settles_old_terms_then_rebinds_after_ack() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        deposit(&mut state, 8, BASE, 10, 2);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        place_sell(&mut state, 200, 901, 8, 100, 10);
        bind(&mut state, 100, 7, 10);
        bind(&mut state, 200, 7, 20);
        assert!(
            state
                .apply(&LedgerCommand::AmendIntent {
                    order_id: 100,
                    new_price: Fixed::from_units(101),
                    new_volume: Fixed::from_units(10),
                    new_hold_amount: Fixed::from_units(1_010),
                })
                .is_ok()
        );
        // Dispatcher accepted the engine amend: only close the outbox record.
        let ack = state.apply(&LedgerCommand::AckAmendDispatch { order_id: 100 });
        assert!(
            matches!(ack.outcome, LedgerOutcome::Intent { .. }),
            "{ack:?}"
        );
        let order = state.order(100).unwrap();
        assert_eq!(order.price, Fixed::from_units(100));
        assert_eq!(order.engine_sequence, Some(10));
        assert!(order.pending_amend.is_some());
        assert_eq!(
            state.order_view(100).unwrap().amend,
            Some(OutboxState::Done)
        );

        // The engine log has a fill on the old sequence before the Amended
        // event, and the ingestor sees both in order after the dispatcher ack.
        let response = apply_events(
            &mut state,
            vec![
                engine_fill(1, 0, 10, 20, 100, 4, 0, 0),
                amended(2, 10, 11, 101, 10),
            ],
        );
        assert!(
            matches!(
                response.outcome,
                LedgerOutcome::Ingested {
                    applied: 2,
                    skipped: 0,
                    ..
                }
            ),
            "{response:?}"
        );
        let order = state.order(100).unwrap();
        assert_eq!(order.price, Fixed::from_units(101));
        assert_eq!(order.volume, Fixed::from_units(14));
        assert_eq!(order.filled_volume, Fixed::from_units(4));
        assert_eq!(order.open_volume(), Fixed::from_units(10));
        assert_eq!(order.state, OrderState::PartiallyFilled);
        assert_eq!(order.engine_sequence, Some(11));
        assert!(order.pending_amend.is_none());
        assert_eq!(order.hold_amount, Fixed::from_units(1_010));
        assert!(state.order_by_sequence(1, 10).is_none());
        assert_eq!(state.order_by_sequence(1, 11).unwrap().id, 100);
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(8_590));
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(1_010));
        assert_eq!(state.available(7, BASE), Fixed::from_units(4));
        assert_eq!(state.available(8, QUOTE), Fixed::from_units(400));
        state.validate().unwrap();
    }

    #[test]
    fn same_sequence_amend_with_earlier_fill_keeps_new_open_volume() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        deposit(&mut state, 8, BASE, 10, 2);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        place_sell(&mut state, 200, 901, 8, 100, 10);
        bind(&mut state, 100, 7, 10);
        bind(&mut state, 200, 7, 20);
        assert!(
            state
                .apply(&LedgerCommand::AmendIntent {
                    order_id: 100,
                    new_price: Fixed::from_units(100),
                    new_volume: Fixed::from_units(6),
                    new_hold_amount: Fixed::from_units(600),
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&LedgerCommand::AckAmendDispatch { order_id: 100 })
                .is_ok()
        );
        let response = apply_events(
            &mut state,
            vec![
                engine_fill(1, 0, 10, 20, 100, 4, 0, 0),
                amended(2, 10, 10, 100, 6),
            ],
        );
        assert!(
            matches!(
                response.outcome,
                LedgerOutcome::Ingested {
                    applied: 2,
                    skipped: 0,
                    ..
                }
            ),
            "{response:?}"
        );
        let order = state.order(100).unwrap();
        assert_eq!(order.price, Fixed::from_units(100));
        assert_eq!(order.volume, Fixed::from_units(10));
        assert_eq!(order.filled_volume, Fixed::from_units(4));
        assert_eq!(order.open_volume(), Fixed::from_units(6));
        assert_eq!(order.engine_sequence, Some(10));
        assert!(order.pending_amend.is_none());
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(600));
        assert_eq!(state.available(7, BASE), Fixed::from_units(4));
        state.validate().unwrap();
    }

    #[test]
    fn cancel_after_dispatched_amend_waits_for_amended_event_then_cancels_new_identity() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        bind(&mut state, 100, 7, 10);
        assert!(
            state
                .apply(&LedgerCommand::AmendIntent {
                    order_id: 100,
                    new_price: Fixed::from_units(101),
                    new_volume: Fixed::from_units(10),
                    new_hold_amount: Fixed::from_units(1_010),
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&LedgerCommand::AckAmendDispatch { order_id: 100 })
                .is_ok()
        );
        let cancel = state.apply(&LedgerCommand::CancelIntent { order_id: 100 });
        assert!(cancel.is_ok(), "{cancel:?}");
        let order = state.order(100).unwrap();
        assert!(order.cancel_pending);
        assert!(order.pending_amend.is_some());
        assert_eq!(order.price, Fixed::from_units(100));
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(1_010));
        assert_eq!(
            state.order_view(100).unwrap().cancel,
            Some(OutboxState::Pending)
        );

        // The ordered Amended event confirms the new terms and moves the
        // order to the engine's amended identity; the cancel stays queued.
        let amended_event = amended(1, 10, 11, 101, 10);
        let response = apply_events(&mut state, vec![amended_event]);
        assert!(
            matches!(response.outcome, LedgerOutcome::Ingested { applied: 1, .. }),
            "{response:?}"
        );
        let order = state.order(100).unwrap();
        assert_eq!(order.price, Fixed::from_units(101));
        assert_eq!(order.engine_sequence, Some(11));
        assert!(order.cancel_pending);
        assert!(order.pending_amend.is_none());
        assert_eq!(state.order_by_sequence(1, 11).unwrap().id, 100);

        let cancelled = EngineEvent {
            event_id: EventId {
                log_index: 2,
                ordinal: 0,
            },
            kind: EngineEventKind::Cancelled,
            order_sequence: 11,
            counterparty_sequence: None,
            previous_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::from_units(101),
            volume: Fixed::from_units(10),
            notional: Fixed::ZERO,
            taker_fee: Fixed::ZERO,
            taker_fee_leg: FeeLeg::Quote,
            maker_fee: Fixed::ZERO,
            maker_fee_leg: FeeLeg::Quote,
        };
        let response = apply_events(&mut state, vec![cancelled]);
        assert!(
            matches!(response.outcome, LedgerOutcome::Ingested { applied: 1, .. }),
            "{response:?}"
        );
        let order = state.order(100).unwrap();
        assert_eq!(order.state, OrderState::Cancelled);
        assert!(!order.cancel_pending);
        assert_eq!(state.available(7, QUOTE), Fixed::from_units(10_000));
        assert_eq!(state.held(7, QUOTE), Fixed::ZERO);
        state.validate().unwrap();
    }

    #[test]
    fn settle_batch_is_atomic_and_idempotent() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        deposit(&mut state, 8, BASE, 10, 2);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        place_sell(&mut state, 200, 901, 8, 100, 10);
        bind(&mut state, 100, 7, 10);
        bind(&mut state, 200, 7, 20);

        let fill = |event: FillKey, volume: i128| FillInstruction {
            event,
            taker_order: 100,
            maker_order: 200,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(volume),
            notional: Fixed::from_units(100 * volume),
            taker_fee: Fixed::ZERO,
            taker_fee_asset: QUOTE,
            maker_fee: Fixed::ZERO,
            maker_fee_asset: QUOTE,
        };
        let batch = LedgerCommand::SettleBatch {
            settlement_id: 55,
            fills: vec![fill((1, 7, 1, 0), 4), fill((1, 7, 2, 0), 6)],
        };
        let response = state.apply(&batch);
        assert!(matches!(
            response.outcome,
            LedgerOutcome::BatchSettled {
                settlement_id: 55,
                applied: 2
            }
        ));
        assert_eq!(state.order(100).unwrap().state, OrderState::Filled);
        assert_eq!(state.order(200).unwrap().state, OrderState::Filled);
        assert_eq!(state.available(7, BASE), Fixed::from_units(10));
        assert!(state.journal.is_none());
        state.validate().unwrap();

        let replay = state.apply(&batch);
        assert!(matches!(
            replay.outcome,
            LedgerOutcome::BatchSettled {
                settlement_id: 55,
                applied: 0
            }
        ));
        assert_eq!(state.available(7, BASE), Fixed::from_units(10));

        let conflicting = state.apply(&LedgerCommand::SettleBatch {
            settlement_id: 55,
            fills: vec![fill((1, 7, 3, 0), 1)],
        });
        assert_eq!(
            conflicting.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::DuplicateSettlement
            }
        );
        state.validate().unwrap();
    }

    #[test]
    fn settle_batch_rolls_back_all_fills_when_one_is_invalid() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 10_000, 1);
        deposit(&mut state, 8, BASE, 10, 2);
        place_buy(&mut state, 100, 900, 7, 100, 10, 1_000);
        place_sell(&mut state, 200, 901, 8, 100, 10);
        bind(&mut state, 100, 7, 10);
        bind(&mut state, 200, 7, 20);

        let valid = FillInstruction {
            event: (1, 7, 4, 0),
            taker_order: 100,
            maker_order: 200,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(10),
            notional: Fixed::from_units(1_000),
            taker_fee: Fixed::ZERO,
            taker_fee_asset: QUOTE,
            maker_fee: Fixed::ZERO,
            maker_fee_asset: QUOTE,
        };
        let invalid = FillInstruction {
            event: (1, 7, 5, 0),
            taker_order: 100,
            maker_order: 999,
            ..valid
        };
        let response = state.apply(&LedgerCommand::SettleBatch {
            settlement_id: 56,
            fills: vec![valid, invalid],
        });
        assert_eq!(
            response.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::OrderNotFound
            }
        );
        assert_eq!(state.order(100).unwrap().filled_volume, Fixed::ZERO);
        assert_eq!(state.order(100).unwrap().state, OrderState::Open);
        assert_eq!(state.order(200).unwrap().state, OrderState::Open);
        assert_eq!(state.held(7, QUOTE), Fixed::from_units(1_000));
        assert!(!state.seen_settlements.contains_key(&56));
        assert!(state.journal.is_none());
        state.validate().unwrap();
    }

    #[test]
    fn randomized_intent_lifecycle_preserves_invariants() {
        let mut state = LedgerState::default();
        deposit(&mut state, 7, QUOTE, 1_000_000, 1);
        deposit(&mut state, 8, BASE, 100_000, 2);
        let mut seed = 0x5eed_1234_abcd_9876u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut orders = Vec::new();
        let mut next_order = 1_000u128;

        for step in 0..500 {
            let choice = next() % 10;
            match choice {
                0..=3 => {
                    let order = next_order;
                    next_order += 1;
                    let user = if next() % 2 == 0 { 7 } else { 8 };
                    let volume = (next() % 5 + 1) as i128;
                    let price = (next() % 20 + 90) as i128;
                    let side = if next() % 2 == 0 {
                        OrderSide::Buy
                    } else {
                        OrderSide::Sell
                    };
                    let response = match side {
                        OrderSide::Buy => place_buy(
                            &mut state,
                            order,
                            order,
                            user,
                            price,
                            volume,
                            price * volume,
                        ),
                        OrderSide::Sell => {
                            place_sell(&mut state, order, order, user, price, volume)
                        }
                    };
                    if response.is_ok() {
                        orders.push(order);
                    }
                }
                4 | 5 => {
                    if !orders.is_empty() {
                        let index = next() as usize % orders.len();
                        let order = orders[index];
                        state.apply(&LedgerCommand::CancelIntent { order_id: order });
                    }
                }
                6 | 7 => {
                    if !orders.is_empty() {
                        let index = next() as usize % orders.len();
                        let order = orders[index];
                        if let Some(intent) = state.order(order).copied()
                            && !intent.state.is_terminal()
                            && intent.pending_amend.is_none()
                        {
                            let volume = (next() % 5 + 1) as i128;
                            let target = match intent.side {
                                OrderSide::Buy => {
                                    intent.price.raw() / 1_000_000_000_000_000_000 * volume
                                }
                                OrderSide::Sell => volume,
                            };
                            state.apply(&LedgerCommand::AmendIntent {
                                order_id: order,
                                new_price: intent.price,
                                new_volume: Fixed::from_units(volume),
                                new_hold_amount: Fixed::from_units(target),
                            });
                        }
                    }
                }
                8 | 9 => {
                    let open = orders
                        .iter()
                        .copied()
                        .filter(|id| {
                            state
                                .order(*id)
                                .map(|order| !order.state.is_terminal())
                                .unwrap_or(false)
                        })
                        .collect::<Vec<_>>();
                    if open.len() >= 2 {
                        let taker = open[next() as usize % open.len()];
                        let maker = open[next() as usize % open.len()];
                        if taker != maker {
                            let taker_order = state.order(taker).copied().unwrap();
                            let maker_order = state.order(maker).copied().unwrap();
                            if taker_order.side != maker_order.side {
                                let open_volume = std::cmp::min(
                                    (taker_order.volume.raw() - taker_order.filled_volume.raw())
                                        / 1_000_000_000_000_000_000,
                                    (maker_order.volume.raw() - maker_order.filled_volume.raw())
                                        / 1_000_000_000_000_000_000,
                                );
                                if open_volume > 0 {
                                    let volume = (next() % open_volume as u64 + 1) as i128;
                                    let price = maker_order.price;
                                    let taker_fee = if next() % 3 == 0 { 1 } else { 0 };
                                    let notional = price.raw() / 1_000_000_000_000_000_000 * volume;
                                    state.apply(&LedgerCommand::SettleFill {
                                        event: (1, 1, step, 0),
                                        taker_order: taker,
                                        maker_order: maker,
                                        price,
                                        volume: Fixed::from_units(volume),
                                        notional: Fixed::from_units(notional),
                                        taker_fee: Fixed::from_units(taker_fee),
                                        taker_fee_asset: QUOTE,
                                        maker_fee: Fixed::ZERO,
                                        maker_fee_asset: QUOTE,
                                    });
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            state.validate().unwrap_or_else(|error| {
                panic!("step {step} broke an invariant: {error}");
            });
        }
    }
}
