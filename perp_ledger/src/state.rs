//! Deterministic in-memory perpetual-ledger state.
//!
//! The perp ledger is a double-entry collateral ledger plus the authoritative
//! position/order/outbox state. A user's available/held USDT buckets live here;
//! spot balances stay in the spot ledger and move only through the idempotent
//! collateral bridge.
//!
//! Hot apply uses `FxHashMap`; snapshots use a sorted canonical representation.
//! Mark ticks are not part of this state: a mark is an observation. Only a
//! `SetMarkCheckpoint` (read/backstop) or an accepted risk decision belongs in
//! the log; normal placements/fills carry no mark.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::VecDeque;

use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderType;
use matchengine_raft::order_book::TimeInForce;
use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;
use serde::Deserialize;
use serde::Serialize;

use crate::types::AccountView;
use crate::types::AssetId;
use crate::types::BRIDGE_REF_NAMESPACE;
use crate::types::BridgeBacking;
use crate::types::BridgeDirection;
use crate::types::BridgeState;
use crate::types::BridgeStats;
use crate::types::BridgeTransfer;
use crate::types::ClientKey;
use crate::types::ConditionalOrder;
use crate::types::ConditionalState;
use crate::types::DecisionId;
use crate::types::DecisionRecord;
use crate::types::FillKey;
use crate::types::FundingState;
use crate::types::FundingSweep;
use crate::types::HoldId;
use crate::types::INSURANCE_REF_NAMESPACE;
use crate::types::InstrumentId;
use crate::types::InstrumentSpec;
use crate::types::InsuranceFund;
use crate::types::MarkPoint;
use crate::types::OrderId;
use crate::types::OrderIntent;
use crate::types::OrderSide;
use crate::types::OrderState;
use crate::types::OrderView;
use crate::types::OutboxKind;
use crate::types::OutboxLease;
use crate::types::OutboxRecord;
use crate::types::OutboxState;
use crate::types::PendingAmend;
use crate::types::PerpCommand;
use crate::types::PerpErrorCode;
use crate::types::PerpEvent;
use crate::types::PerpEventKind;
use crate::types::PerpOutcome;
use crate::types::PerpPosting;
use crate::types::PerpResponse;
use crate::types::PerpStats;
use crate::types::Position;
use crate::types::PositionRisk;
use crate::types::PositionState;
use crate::types::PositionView;
use crate::types::RouterBinding;
use crate::types::TargetId;
use crate::types::TargetStatus;
use crate::types::TransferId;
use crate::types::TransferRecord;
use crate::types::TriggerKind;
use crate::types::TriggerSource;
use crate::types::UserId;
use crate::types::bridge_next;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum AccountOwner {
    User(UserId),
    External,
    Insurance(u32),
    Fee,
    Clearing,
    Funding,
}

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

    pub const fn external(asset: AssetId) -> Self {
        Self {
            owner: AccountOwner::External,
            asset,
            bucket: Bucket::Available,
        }
    }

    pub const fn fee(asset: AssetId) -> Self {
        Self {
            owner: AccountOwner::Fee,
            asset,
            bucket: Bucket::Available,
        }
    }

    pub const fn clearing(asset: AssetId) -> Self {
        Self {
            owner: AccountOwner::Clearing,
            asset,
            bucket: Bucket::Available,
        }
    }

    pub const fn funding(asset: AssetId) -> Self {
        Self {
            owner: AccountOwner::Funding,
            asset,
            bucket: Bucket::Available,
        }
    }

    pub const fn insurance(pool: u32, asset: AssetId) -> Self {
        Self {
            owner: AccountOwner::Insurance(pool),
            asset,
            bucket: Bucket::Available,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Buckets {
    pub available: Fixed,
    pub held: Fixed,
}

/// Per-instrument liquidation index. Longs and shorts are separate price
/// maps so a mark-crossing scan never walks the other side.
#[derive(Debug, Clone, Default)]
pub struct RiskIndex {
    pub longs: BTreeMap<(Fixed, UserId), ()>,
    pub shorts: BTreeMap<(Fixed, UserId), ()>,
}

impl RiskIndex {
    fn insert(&mut self, price: Fixed, size: Fixed, user: UserId) {
        if size.raw() > 0 {
            self.longs.insert((price, user), ());
        } else if size.raw() < 0 {
            self.shorts.insert((price, user), ());
        }
    }

    fn remove(&mut self, price: Fixed, size: Fixed, user: UserId) {
        if size.raw() > 0 {
            self.longs.remove(&(price, user));
        } else if size.raw() < 0 {
            self.shorts.remove(&(price, user));
        }
    }

    fn is_empty(&self) -> bool {
        self.longs.is_empty() && self.shorts.is_empty()
    }
}

/// Bounded retention for mark-decision audit records. Old decisions are
/// evicted from the read surface; replay determinism does not depend on them.
pub const MAX_DECISIONS: usize = 65_536;
/// Bounded replicated sequence→cell binding log used by the D21 router.
pub const MAX_BINDINGS: usize = 1_000_000;
/// Maximum bytes for a decision reason or evidence string.
pub const MAX_DECISION_TEXT: usize = 512;
/// Liquidation orders live above the BFF's small client order-id range.
const LIQUIDATION_ORDER_BASE: u128 = 1 << 64;

/// Deterministic funding-shortfall decision id.
fn funding_shortfall_decision_id(instrument: InstrumentId, epoch: u64) -> DecisionId {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"perp-funding-shortfall");
    hasher.update(&instrument.to_le_bytes());
    hasher.update(&epoch.to_le_bytes());
    let hash = hasher.finalize();
    u128::from(u64::from_le_bytes(
        hash.as_bytes()[..8]
            .try_into()
            .expect("8-byte funding shortfall hash"),
    ))
    .max(1)
}

/// Deterministic ADL/socialized-loss decision id for one payer.
fn adl_decision_id(base: DecisionId, user: UserId) -> DecisionId {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"perp-adl");
    hasher.update(&base.to_le_bytes());
    hasher.update(&user.to_le_bytes());
    let hash = hasher.finalize();
    u128::from(u64::from_le_bytes(
        hash.as_bytes()[..8]
            .try_into()
            .expect("8-byte ADL decision hash"),
    ))
    .max(1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct TriggerKey {
    kind: TriggerKind,
    side: OrderSide,
    price: Fixed,
    order_id: OrderId,
}

impl TriggerKey {
    const fn new(order: &ConditionalOrder) -> Self {
        Self {
            kind: order.trigger_kind,
            side: order.side,
            price: order.trigger_price,
            order_id: order.id,
        }
    }
}

/// True when `mark` crosses the conditional trigger. A take-profit sell and a
/// stop-loss buy trigger at or above the trigger price; a take-profit buy and a
/// stop-loss sell trigger at or below it.
fn trigger_crossed(kind: TriggerKind, side: OrderSide, trigger_price: Fixed, mark: Fixed) -> bool {
    match (kind, side) {
        (TriggerKind::TakeProfit, OrderSide::Sell) | (TriggerKind::StopLoss, OrderSide::Buy) => {
            mark >= trigger_price
        }
        (TriggerKind::TakeProfit, OrderSide::Buy) | (TriggerKind::StopLoss, OrderSide::Sell) => {
            mark <= trigger_price
        }
        (TriggerKind::Liquidate | TriggerKind::Adl, _) => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    pub id: HoldId,
    pub user: UserId,
    pub asset: AssetId,
    pub remaining: Fixed,
    pub order_id: Option<OrderId>,
}

/// Sorted canonical snapshot representation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalState {
    pub accounts: Vec<(AccountKey, Buckets)>,
    pub holds: Vec<(HoldId, Hold)>,
    pub instruments: Vec<(InstrumentId, InstrumentSpec)>,
    pub positions: Vec<((UserId, InstrumentId), Position)>,
    pub orders: Vec<(OrderId, OrderIntent)>,
    pub client_keys: Vec<((UserId, ClientKey), OrderId)>,
    pub sequence_orders: Vec<((TargetId, u64), OrderId)>,
    pub outbox: Vec<((OrderId, OutboxKind), OutboxRecord)>,
    pub seen_transfers: Vec<(TransferId, TransferRecord)>,
    pub seen_fills: Vec<FillKey>,
    pub engine_cursors: Vec<((TargetId, u64), EventId)>,
    pub mark_checkpoint: Vec<(InstrumentId, MarkPoint)>,
    pub funding: Vec<(InstrumentId, FundingState)>,
    pub funding_sweeps: Vec<((InstrumentId, u64), FundingSweep)>,
    pub insurance_pools: Vec<(u32, InsuranceFund)>,
    pub mark_epoch: u64,
    pub outbox_seq: u64,
    pub seq: u64,
    /// Replicated dispatcher leases (snapshot v4). Appended after `seq` so a
    /// future schema can accept a trailing defaulted field.
    pub outbox_leases: Vec<((OrderId, OutboxKind), OutboxLease)>,
    /// Mark-price conditionals and their client-key namespace (snapshot v5).
    pub conditionals: Vec<(OrderId, ConditionalOrder)>,
    pub conditional_client_keys: Vec<((UserId, ClientKey), OrderId)>,
    /// Bounded decision audit records in insertion order.
    pub decisions: Vec<DecisionRecord>,
    /// Per-target close-only gates.
    pub target_status: Vec<(TargetId, TargetStatus)>,
    /// Sequence→cell bindings in append order (the router's replay log).
    pub bindings: Vec<RouterBinding>,
    pub router_seq: u64,
    /// Collateral bridge transfers and the worker's last backing observation
    /// (snapshot v6).
    pub bridge_transfers: Vec<(TransferId, BridgeTransfer)>,
    pub bridge_backing: Vec<(AssetId, BridgeBacking)>,
}

#[derive(Debug, Clone, Default)]
pub struct PerpState {
    accounts: FxHashMap<AccountKey, Buckets>,
    holds: FxHashMap<HoldId, Hold>,
    instruments: FxHashMap<InstrumentId, InstrumentSpec>,
    positions: FxHashMap<(UserId, InstrumentId), Position>,
    orders: FxHashMap<OrderId, OrderIntent>,
    client_keys: FxHashMap<(UserId, ClientKey), OrderId>,
    conditionals: FxHashMap<OrderId, ConditionalOrder>,
    conditional_client_keys: FxHashMap<(UserId, ClientKey), OrderId>,
    conditional_index: FxHashMap<InstrumentId, BTreeSet<TriggerKey>>,
    decisions: FxHashMap<DecisionId, DecisionRecord>,
    decision_queue: VecDeque<DecisionId>,
    sequence_orders: FxHashMap<(TargetId, u64), OrderId>,
    bindings: FxHashMap<(TargetId, u64), RouterBinding>,
    binding_log: VecDeque<RouterBinding>,
    router_seq: u64,
    target_status: FxHashMap<TargetId, TargetStatus>,
    /// Durable collateral-bridge transfer table (snapshot v6). The spot leg
    /// uses the existing spot Deposit/Withdraw primitives; the escrow account
    /// is a reserved spot user id, so the spot ledger schema is unchanged.
    bridge_transfers: FxHashMap<TransferId, BridgeTransfer>,
    /// Pending transfers ordered by `(created_ms, transfer_id)` for the worker.
    bridge_pending: BTreeSet<(u64, TransferId)>,
    /// Last reconciliation observation per collateral asset.
    bridge_backing: FxHashMap<AssetId, BridgeBacking>,
    outbox: FxHashMap<(OrderId, OutboxKind), OutboxRecord>,
    outbox_leases: FxHashMap<(OrderId, OutboxKind), OutboxLease>,
    seen_transfers: FxHashMap<TransferId, TransferRecord>,
    seen_fills: FxHashSet<FillKey>,
    engine_cursors: FxHashMap<(TargetId, u64), EventId>,
    mark_checkpoint: FxHashMap<InstrumentId, MarkPoint>,
    funding: FxHashMap<InstrumentId, FundingState>,
    funding_sweeps: FxHashMap<(InstrumentId, u64), FundingSweep>,
    insurance_pools: FxHashMap<u32, InsuranceFund>,
    open_interest: FxHashMap<InstrumentId, Fixed>,
    position_counts: FxHashMap<InstrumentId, u64>,
    instrument_positions: FxHashMap<InstrumentId, std::collections::BTreeSet<UserId>>,
    risk_index: FxHashMap<InstrumentId, RiskIndex>,
    /// One active liquidation order per position, maintained for O(1)
    /// duplicate checks during a mass-crash scan. Rebuilt from the order and
    /// decision logs on restart; not part of the snapshot.
    active_liquidations: FxHashMap<(UserId, InstrumentId), OrderId>,
    mark_epoch: u64,
    outbox_seq: u64,
    seq: u64,
}

impl PerpState {
    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn stats(&self) -> PerpStats {
        PerpStats {
            accounts: self.accounts.len() as u64,
            holds: self.holds.len() as u64,
            instruments: self.instruments.len() as u64,
            positions: self.position_counts.values().sum(),
            orders: self.orders.len() as u64,
            conditional_orders: self.conditionals.len() as u64,
            decisions: self.decisions.len() as u64,
            bindings: self.bindings.len() as u64,
            pending_outbox: self
                .outbox
                .values()
                .filter(|record| record.state == OutboxState::Pending)
                .count() as u64,
            outbox_leases: self.outbox_leases.len() as u64,
            funding_sweeps: self.funding_sweeps.len() as u64,
            insurance_pools: self.insurance_pools.len() as u64,
            liquidations: self
                .decisions
                .values()
                .filter(|record| record.trigger_kind == TriggerKind::Liquidate)
                .count() as u64,
            bridge_pending: self
                .bridge_transfers
                .values()
                .filter(|transfer| transfer.state == BridgeState::Pending)
                .count() as u64,
            bridge_complete: self
                .bridge_transfers
                .values()
                .filter(|transfer| transfer.state == BridgeState::Complete)
                .count() as u64,
            bridge_failed: self
                .bridge_transfers
                .values()
                .filter(|transfer| transfer.state == BridgeState::Failed)
                .count() as u64,
            seq: self.seq,
        }
    }

    pub fn account_view(&self, user: UserId, asset: AssetId) -> AccountView {
        let available = self
            .accounts
            .get(&AccountKey::user(user, asset, Bucket::Available))
            .copied()
            .unwrap_or_default()
            .available;
        let held = self
            .accounts
            .get(&AccountKey::user(user, asset, Bucket::Held))
            .copied()
            .unwrap_or_default()
            .held;
        AccountView {
            available,
            held,
            seq: self.seq,
        }
    }

    pub fn available(&self, user: UserId, asset: AssetId) -> Fixed {
        self.accounts
            .get(&AccountKey::user(user, asset, Bucket::Available))
            .map_or(Fixed::ZERO, |buckets| buckets.available)
    }

    pub fn held(&self, user: UserId, asset: AssetId) -> Fixed {
        self.accounts
            .get(&AccountKey::user(user, asset, Bucket::Held))
            .map_or(Fixed::ZERO, |buckets| buckets.held)
    }

    pub fn instrument(&self, instrument: InstrumentId) -> Option<InstrumentSpec> {
        self.instruments.get(&instrument).cloned()
    }

    pub fn position_view(&self, user: UserId, instrument: InstrumentId) -> Option<PositionView> {
        let position = self.positions.get(&(user, instrument)).copied()?;
        Some(PositionView {
            position,
            mark: self.mark_checkpoint.get(&instrument).copied(),
        })
    }

    pub fn positions_view(&self, user: UserId) -> Vec<PositionView> {
        let mut positions: Vec<_> = self
            .positions
            .iter()
            .filter(|((owner, _), _)| *owner == user)
            .map(|((_, instrument), position)| PositionView {
                position: *position,
                mark: self.mark_checkpoint.get(instrument).copied(),
            })
            .collect();
        positions.sort_by_key(|view| view.position.instrument);
        positions
    }

    pub fn mark_view(&self, instrument: InstrumentId) -> Option<MarkPoint> {
        self.mark_checkpoint.get(&instrument).copied()
    }

    pub fn funding_view(&self, instrument: InstrumentId) -> Option<FundingState> {
        self.funding.get(&instrument).copied()
    }

    pub fn funding_sweep_view(&self, instrument: InstrumentId, epoch: u64) -> Option<FundingSweep> {
        self.funding_sweeps.get(&(instrument, epoch)).copied()
    }

    pub fn insurance_view(&self, pool: u32) -> Option<InsuranceFund> {
        self.insurance_pools.get(&pool).copied()
    }

    pub fn instrument_risk(
        &self,
        instrument: InstrumentId,
    ) -> Option<crate::types::InstrumentRiskView> {
        let spec = self.instruments.get(&instrument)?;
        Some(crate::types::InstrumentRiskView {
            instrument,
            mark: self.mark_checkpoint.get(&instrument).copied(),
            funding: self.funding.get(&instrument).copied(),
            insurance: self.insurance_pools.get(&spec.insurance_pool).copied(),
            open_interest: self
                .open_interest
                .get(&instrument)
                .copied()
                .unwrap_or(Fixed::ZERO),
            positions: self.position_counts.get(&instrument).copied().unwrap_or(0),
            seq: self.seq,
        })
    }

    pub fn order_view(&self, order_id: OrderId) -> Option<OrderView> {
        let order = *self.orders.get(&order_id)?;
        Some(OrderView {
            order,
            submit: self
                .outbox
                .get(&(order_id, OutboxKind::Submit))
                .map_or(OutboxState::Pending, |record| record.state),
            cancel: self
                .outbox
                .get(&(order_id, OutboxKind::Cancel))
                .map(|record| record.state),
            amend: self
                .outbox
                .get(&(order_id, OutboxKind::Amend))
                .map(|record| record.state),
        })
    }

    pub fn order_by_sequence(&self, target: TargetId, sequence: u64) -> Option<OrderView> {
        let order_id = *self.sequence_orders.get(&(target, sequence))?;
        self.order_view(order_id)
    }

    pub fn conditional(&self, order_id: OrderId) -> Option<ConditionalOrder> {
        self.conditionals.get(&order_id).cloned()
    }

    /// Bounded newest-first conditionals for one user. The set is small (only
    /// open/cancelled/triggered TP/SL records), so a scan keeps the snapshot
    /// schema unchanged; a per-user index is a later scale optimization.
    pub fn conditionals(&self, user: UserId, limit: usize) -> Vec<ConditionalOrder> {
        let mut rows: Vec<ConditionalOrder> = self
            .conditionals
            .values()
            .filter(|conditional| conditional.user == user)
            .cloned()
            .collect();
        rows.sort_by(|left, right| {
            right
                .created_seq
                .cmp(&left.created_seq)
                .then_with(|| right.id.cmp(&left.id))
        });
        rows.truncate(limit.clamp(1, 256));
        rows
    }

    pub fn decision(&self, decision_id: DecisionId) -> Option<DecisionRecord> {
        self.decisions.get(&decision_id).cloned()
    }

    /// Bounded page of pending conditionals whose trigger is crossed by
    /// `mark`. The four ranges are the ordered-index scan described in the
    /// design; the trigger service never scans every conditional order.
    pub fn triggerable(
        &self,
        instrument: InstrumentId,
        mark: Fixed,
        cursor: Option<OrderId>,
        limit: usize,
    ) -> Vec<ConditionalOrder> {
        if mark <= Fixed::ZERO {
            return Vec::new();
        }
        let Some(index) = self.conditional_index.get(&instrument) else {
            return Vec::new();
        };
        let min = Fixed::from_raw(i128::MIN);
        let max = Fixed::from_raw(i128::MAX);
        let mut ids = Vec::new();
        for kind in [TriggerKind::TakeProfit, TriggerKind::StopLoss] {
            for side in [OrderSide::Buy, OrderSide::Sell] {
                let crossed_below = matches!(
                    (kind, side),
                    (TriggerKind::TakeProfit, OrderSide::Buy)
                        | (TriggerKind::StopLoss, OrderSide::Sell)
                );
                // `crossed_below` fires when `mark <= trigger_price`, so the
                // crossed trigger prices are `[mark, MAX]`; otherwise they are
                // `[MIN, mark]`.
                let (start_price, end_price) = if crossed_below {
                    (mark, max)
                } else {
                    (min, mark)
                };
                let start = TriggerKey {
                    kind,
                    side,
                    price: start_price,
                    order_id: 0,
                };
                let end = TriggerKey {
                    kind,
                    side,
                    price: end_price,
                    order_id: OrderId::MAX,
                };
                for key in index.range(start..=end) {
                    ids.push(key.order_id);
                }
            }
        }
        ids.sort_unstable();
        ids.dedup();
        if let Some(cursor) = cursor {
            ids.retain(|order_id| *order_id > cursor);
        }
        ids.truncate(limit.clamp(1, 4096));
        ids.into_iter()
            .filter_map(|order_id| self.conditionals.get(&order_id).cloned())
            .collect()
    }

    pub fn target_status(&self, target: TargetId) -> Option<TargetStatus> {
        self.target_status.get(&target).cloned()
    }

    pub fn binding(&self, target: TargetId, sequence: u64) -> Option<RouterBinding> {
        self.bindings.get(&(target, sequence)).copied()
    }

    /// Replays the replicated sequence→cell binding log after `after_seq`.
    pub fn bindings_since(&self, after_seq: u64, limit: usize) -> Vec<RouterBinding> {
        self.binding_log
            .iter()
            .filter(|binding| binding.seq > after_seq)
            .take(limit.clamp(1, 8192))
            .copied()
            .collect()
    }

    /// True when this cell has applied `(target, log_index, ordinal)`. This is
    /// the cross-cell completeness receipt exposed to the router.
    pub fn posting_applied(&self, target: TargetId, log_index: u64, ordinal: u32) -> bool {
        self.seen_fills.contains(&(target, log_index, ordinal))
    }

    pub fn bridge_transfer(&self, transfer_id: TransferId) -> Option<BridgeTransfer> {
        self.bridge_transfers.get(&transfer_id).cloned()
    }

    /// Pending transfers in creation order, bounded by `limit`.
    pub fn pending_bridge_transfers(&self, limit: usize) -> Vec<BridgeTransfer> {
        self.bridge_pending
            .iter()
            .take(limit.clamp(1, 4096))
            .filter_map(|(_, transfer_id)| self.bridge_transfers.get(transfer_id).cloned())
            .collect()
    }

    pub fn bridge_transfers_by_state(
        &self,
        state: Option<BridgeState>,
        limit: usize,
    ) -> Vec<BridgeTransfer> {
        let mut transfers: Vec<_> = self
            .bridge_transfers
            .values()
            .filter(|transfer| state.is_none_or(|state| transfer.state == state))
            .cloned()
            .collect();
        transfers.sort_by_key(|transfer| (transfer.created_ms, transfer.transfer_id));
        transfers.truncate(limit.clamp(1, 4096));
        transfers
    }

    pub fn bridge_stats(&self) -> BridgeStats {
        let mut stats = BridgeStats {
            total: self.bridge_transfers.len() as u64,
            ..BridgeStats::default()
        };
        for transfer in self.bridge_transfers.values() {
            if transfer.is_pending() {
                stats.pending += 1;
                stats.pending_amount += transfer.amount;
            } else if transfer.state == BridgeState::Complete {
                stats.complete += 1;
            } else {
                stats.failed += 1;
            }
        }
        stats.oldest_pending_ms = self
            .bridge_pending
            .first()
            .map(|(created_ms, _)| *created_ms);
        stats
    }

    /// Total user collateral that the spot escrow must back. User holds and
    /// position margin are both part of the same liability.
    pub fn bridge_liability(&self, asset: AssetId) -> Fixed {
        self.accounts
            .iter()
            .filter(|(key, _)| key.asset == asset && matches!(key.owner, AccountOwner::User(_)))
            .map(|(_, buckets)| buckets.available + buckets.held)
            .fold(Fixed::ZERO, |total, value| total + value)
    }

    pub fn bridge_backing(&self, asset: AssetId) -> Option<BridgeBacking> {
        self.bridge_backing.get(&asset).cloned()
    }

    /// Missing backing data is treated as healthy so a pure perp-ledger test or
    /// a not-yet-reconciled unit can trade; an explicit under-backed observation
    /// blocks new risk.
    pub fn bridge_backed(&self, asset: AssetId) -> bool {
        self.bridge_backing
            .get(&asset)
            .is_none_or(|backing| backing.backed)
    }

    pub fn order(&self, order_id: OrderId) -> Option<OrderIntent> {
        self.orders.get(&order_id).copied()
    }

    pub fn outbox(&self) -> &FxHashMap<(OrderId, OutboxKind), OutboxRecord> {
        &self.outbox
    }

    pub fn engine_cursor(&self, target: TargetId, engine_id: u64) -> Option<EventId> {
        self.engine_cursors.get(&(target, engine_id)).copied()
    }

    pub fn pending_outbox(&self, limit: usize) -> Vec<OutboxRecord> {
        let mut records: Vec<_> = self
            .outbox
            .values()
            .filter(|record| record.state == OutboxState::Pending)
            .copied()
            .collect();
        records.sort_by_key(|record| record.seq);
        records.truncate(limit);
        records
    }

    /// Read-only preview of the records `claim_outbox` would take for this
    /// worker at `now_ms`. `AwaitPending` uses it as its wakeup condition so a
    /// dispatcher waiting on another worker's unexpired lease does not spin.
    pub fn claimable_outbox(
        &self,
        worker: u64,
        now_ms: u64,
        limit: usize,
        targets: &[TargetId],
    ) -> Vec<OutboxRecord> {
        let mut records = self
            .outbox
            .values()
            .copied()
            .filter(|record| self.record_claimable(record, worker, now_ms, targets))
            .collect::<Vec<_>>();
        records.sort_unstable_by_key(|record| (record.seq, record.order_id, record.kind));
        records.truncate(limit);
        records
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
                || self.orders.get(&record.order_id).is_some_and(|order| {
                    self.instruments
                        .get(&order.instrument)
                        .is_some_and(|spec| targets.contains(&spec.target))
                }))
            && self
                .outbox_leases
                .get(&(record.order_id, record.kind))
                .is_none_or(|lease| lease.owner == worker || lease.expires_at_ms <= now_ms)
    }

    /// Claims up to `limit` pending records for `worker`. A record is
    /// claimable when it has no lease, its lease belongs to the same worker
    /// (renewal), or its lease expired at `now_ms`. The returned `attempts`
    /// count is the value before this claim, so a first-ever claim reads as
    /// zero even though it is recorded.
    pub fn claim_outbox(
        &mut self,
        worker: u64,
        now_ms: u64,
        lease_ms: u64,
        limit: usize,
        targets: &[TargetId],
    ) -> Vec<OutboxRecord> {
        let expires_at_ms = now_ms.saturating_add(lease_ms);
        let mut records = self
            .outbox
            .values()
            .copied()
            .filter(|record| self.record_claimable(record, worker, now_ms, targets))
            .collect::<Vec<_>>();
        records.sort_unstable_by_key(|record| (record.seq, record.order_id, record.kind));
        records.truncate(limit);
        for record in &records {
            self.outbox_leases.insert(
                (record.order_id, record.kind),
                OutboxLease {
                    owner: worker,
                    expires_at_ms,
                },
            );
        }
        records
            .into_iter()
            .inspect(|record| {
                if let Some(stored) = self.outbox.get_mut(&(record.order_id, record.kind)) {
                    stored.attempts = stored.attempts.saturating_add(1);
                }
            })
            .collect()
    }

    pub fn outbox_lease(&self, order_id: OrderId, kind: OutboxKind) -> Option<OutboxLease> {
        self.outbox_leases.get(&(order_id, kind)).copied()
    }

    pub fn apply(&mut self, command: &PerpCommand) -> PerpResponse {
        if let PerpCommand::Batch { commands } = command {
            let batch: Vec<PerpResponse> =
                commands.iter().map(|command| self.apply(command)).collect();
            return PerpResponse {
                seq: self.seq,
                outcome: PerpOutcome::Batch {
                    applied: batch.len() as u32,
                },
                records: Vec::new(),
                batch,
            };
        }

        let seq = self.seq;
        self.seq = self.seq.saturating_add(1);

        if let PerpCommand::ClaimOutbox {
            worker,
            now_ms,
            lease_ms,
            limit,
            targets,
        } = command
        {
            let records = self.claim_outbox(*worker, *now_ms, *lease_ms, *limit as usize, targets);
            return PerpResponse {
                seq,
                outcome: PerpOutcome::OutboxClaimed,
                records,
                batch: Vec::new(),
            };
        }

        match self.apply_inner(command, seq) {
            Ok(outcome) => PerpResponse {
                seq,
                outcome,
                records: Vec::new(),
                batch: Vec::new(),
            },
            Err(code) => PerpResponse {
                seq,
                outcome: PerpOutcome::Rejected { code },
                records: Vec::new(),
                batch: Vec::new(),
            },
        }
    }

    fn apply_inner(
        &mut self,
        command: &PerpCommand,
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        match command {
            PerpCommand::Noop => Ok(PerpOutcome::Empty),
            PerpCommand::ConfigureInstrument { spec } => self.configure_instrument(spec),
            PerpCommand::CreditCollateral {
                transfer_id,
                user,
                asset,
                amount,
            } => self.transfer(*transfer_id, *user, *asset, *amount, true),
            PerpCommand::DebitCollateral {
                transfer_id,
                user,
                asset,
                amount,
            } => self.transfer(*transfer_id, *user, *asset, *amount, false),
            PerpCommand::PlacePerpIntent {
                order_id,
                client_key,
                user,
                instrument,
                side,
                price,
                volume,
                leverage,
                reduce_only,
                hold_id,
                hold_amount,
                engine_order,
            } => self.place_intent(
                *order_id,
                *client_key,
                *user,
                *instrument,
                *side,
                *price,
                *volume,
                *leverage,
                *reduce_only,
                *hold_id,
                *hold_amount,
                *engine_order,
                seq,
            ),
            PerpCommand::CancelPerpIntent { order_id } => self.cancel_intent(*order_id, seq),
            PerpCommand::AmendPerpIntent {
                order_id,
                new_price,
                new_volume,
                new_hold_amount,
            } => self.amend_intent(*order_id, *new_price, *new_volume, *new_hold_amount, seq),
            PerpCommand::PlacePerpConditional {
                order_id,
                client_key,
                user,
                instrument,
                side,
                price,
                volume,
                leverage,
                reduce_only,
                trigger_kind,
                trigger_price,
                trigger_source,
                engine_order,
            } => self.place_conditional(
                *order_id,
                *client_key,
                *user,
                *instrument,
                *side,
                *price,
                *volume,
                *leverage,
                *reduce_only,
                *trigger_kind,
                *trigger_price,
                *trigger_source,
                *engine_order,
                seq,
            ),
            PerpCommand::CancelPerpConditional { order_id } => {
                self.cancel_conditional(*order_id, seq)
            }
            PerpCommand::TriggerPerpConditional {
                decision_id,
                order_id,
                trigger_kind,
                position_seq,
                mark_epoch,
                mark,
                reason,
                evidence,
            } => self.trigger_conditional(
                *decision_id,
                *order_id,
                *trigger_kind,
                *position_seq,
                *mark_epoch,
                *mark,
                reason,
                evidence,
                seq,
            ),
            PerpCommand::SetTargetStatus {
                target,
                close_only,
                reason,
            } => self.set_target_status(*target, *close_only, reason, seq),
            PerpCommand::ApplyPerpPostings {
                target,
                engine_id,
                cursor,
                postings,
            } => self.apply_postings(*target, *engine_id, *cursor, postings, seq),
            PerpCommand::BindPerpOrder {
                order_id,
                engine_id,
                engine_sequence,
                cell,
            } => self.bind_order(*order_id, *engine_id, *engine_sequence, *cell, seq),
            PerpCommand::RejectPerpOrder { order_id } => {
                self.terminate_order(*order_id, OrderState::Rejected, seq)
            }
            PerpCommand::ConfirmAmend { order_id } => self.confirm_amend(*order_id, seq),
            PerpCommand::RejectAmend { order_id } => self.reject_amend(*order_id, seq),
            PerpCommand::AckAmendDispatch { order_id } => self.ack_amend_dispatch(*order_id, seq),
            PerpCommand::CancelPerpOrder { order_id } => {
                self.terminate_order(*order_id, OrderState::Cancelled, seq)
            }
            PerpCommand::ExpirePerpOrder { order_id } => {
                self.terminate_order(*order_id, OrderState::Expired, seq)
            }
            PerpCommand::ApplyPerpEvents {
                target,
                engine_id,
                events,
            } => self.apply_events(*target, *engine_id, events, seq),
            PerpCommand::BeginBridgeTransfer {
                transfer_id,
                user,
                asset,
                amount,
                direction,
                now_ms,
            } => self.begin_bridge_transfer(
                *transfer_id,
                *user,
                *asset,
                *amount,
                *direction,
                *now_ms,
                seq,
            ),
            PerpCommand::AdvanceBridgeTransfer {
                transfer_id,
                to,
                now_ms,
            } => self.advance_bridge_transfer(*transfer_id, *to, *now_ms, seq),
            PerpCommand::FailBridgeTransfer {
                transfer_id,
                reason,
                now_ms,
            } => self.fail_bridge_transfer(*transfer_id, reason, *now_ms, seq),
            PerpCommand::SetBridgeBacking {
                asset,
                spot_escrow,
                liability,
                reason,
                now_ms,
            } => self.set_bridge_backing(*asset, *spot_escrow, *liability, reason, *now_ms, seq),
            PerpCommand::SetMarkCheckpoint { epoch, marks } => {
                self.set_mark_checkpoint(*epoch, marks, seq)
            }
            PerpCommand::BeginFundingSweep {
                instrument,
                funding_epoch,
                funding_index,
                timestamp_ms,
            } => {
                self.begin_funding_sweep(*instrument, *funding_epoch, *funding_index, *timestamp_ms)
            }
            PerpCommand::SettleFundingChunk {
                instrument,
                funding_epoch,
                chunk_id,
                funding_index,
                max_positions,
            } => self.settle_funding_chunk(
                *instrument,
                *funding_epoch,
                *chunk_id,
                *funding_index,
                *max_positions,
            ),
            PerpCommand::EndFundingSweep {
                instrument,
                funding_epoch,
            } => self.end_funding_sweep(*instrument, *funding_epoch),
            PerpCommand::StartLiquidation {
                decision_id,
                user,
                instrument,
                position_seq,
                volume,
                mark_epoch,
                mark,
                reason,
                evidence,
            } => self.start_liquidation(
                *decision_id,
                *user,
                *instrument,
                *position_seq,
                *volume,
                *mark_epoch,
                *mark,
                reason,
                evidence,
                seq,
            ),
            PerpCommand::FundInsurance {
                transfer_id,
                pool,
                asset,
                amount,
            } => self.fund_insurance(*transfer_id, *pool, *asset, *amount),
            PerpCommand::Batch { .. } => unreachable!("batch is handled by apply"),
            PerpCommand::ClaimOutbox { .. } => unreachable!("claim is handled by apply"),
        }
    }

    fn configure_instrument(
        &mut self,
        spec: &InstrumentSpec,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        if spec.instrument_id == 0
            || spec.price_tick <= Fixed::ZERO
            || spec.qty_step <= Fixed::ZERO
            || spec.max_leverage == 0
            || spec.max_order <= Fixed::ZERO
            || spec.max_position <= Fixed::ZERO
        {
            return Err(PerpErrorCode::InvalidInstrument);
        }
        if self.instruments.contains_key(&spec.instrument_id) {
            return Err(PerpErrorCode::InstrumentExists);
        }
        self.instruments.insert(spec.instrument_id, spec.clone());
        self.funding
            .entry(spec.instrument_id)
            .or_insert(FundingState::new(
                spec.funding_interval_ms,
                spec.funding_rate_cap,
            ));
        self.insurance_pools
            .entry(spec.insurance_pool)
            .or_insert(InsuranceFund {
                pool: spec.insurance_pool,
                balance: Fixed::ZERO,
            });
        Ok(PerpOutcome::Configured {
            instrument: spec.instrument_id,
        })
    }

    fn transfer(
        &mut self,
        transfer_id: TransferId,
        user: UserId,
        asset: AssetId,
        amount: Fixed,
        credit: bool,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        let record = TransferRecord {
            user,
            asset,
            amount,
            credit,
        };
        if let Some(existing) = self.seen_transfers.get(&transfer_id) {
            if *existing != record {
                return Err(PerpErrorCode::TransferConflict);
            }
            let view = self.account_view(user, asset);
            return Ok(PerpOutcome::Applied {
                available: view.available,
                held: view.held,
            });
        }
        if amount <= Fixed::ZERO {
            return Err(PerpErrorCode::InvalidOrder);
        }

        if credit {
            self.external(asset).available -= amount;
            self.user_available(user, asset).available += amount;
        } else {
            if self.available(user, asset) < amount {
                return Err(PerpErrorCode::InsufficientCollateral);
            }
            self.user_available(user, asset).available -= amount;
            self.external(asset).available += amount;
        }
        self.seen_transfers.insert(transfer_id, record);
        let view = self.account_view(user, asset);
        Ok(PerpOutcome::Applied {
            available: view.available,
            held: view.held,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn begin_bridge_transfer(
        &mut self,
        transfer_id: TransferId,
        user: UserId,
        asset: AssetId,
        amount: Fixed,
        direction: BridgeDirection,
        now_ms: u64,
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        if amount <= Fixed::ZERO || transfer_id & BRIDGE_REF_NAMESPACE != 0 {
            return Err(PerpErrorCode::InvalidOrder);
        }
        if let Some(existing) = self.bridge_transfers.get(&transfer_id) {
            if existing.user != user
                || existing.asset != asset
                || existing.amount != amount
                || existing.direction != direction
            {
                return Err(PerpErrorCode::TransferConflict);
            }
            return Ok(PerpOutcome::BridgeTransfer {
                transfer_id,
                direction: existing.direction,
                state: existing.state,
            });
        }
        let transfer = BridgeTransfer {
            transfer_id,
            user,
            asset,
            amount,
            direction,
            state: BridgeState::Pending,
            reason: String::new(),
            created_ms: now_ms,
            updated_ms: now_ms,
            updated_seq: seq,
        };
        self.bridge_pending.insert((now_ms, transfer_id));
        self.bridge_transfers.insert(transfer_id, transfer);
        Ok(PerpOutcome::BridgeTransfer {
            transfer_id,
            direction,
            state: BridgeState::Pending,
        })
    }

    fn advance_bridge_transfer(
        &mut self,
        transfer_id: TransferId,
        to: BridgeState,
        now_ms: u64,
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        let transfer = self
            .bridge_transfers
            .get(&transfer_id)
            .ok_or(PerpErrorCode::UnknownBridgeTransfer)?;
        if transfer.state == to {
            return Ok(PerpOutcome::BridgeTransfer {
                transfer_id,
                direction: transfer.direction,
                state: transfer.state,
            });
        }
        if bridge_next(transfer.direction, transfer.state) != Some(to) {
            return Err(PerpErrorCode::InvalidBridgeTransition);
        }
        let (created_ms, direction, terminal) = {
            let transfer = self
                .bridge_transfers
                .get_mut(&transfer_id)
                .ok_or(PerpErrorCode::UnknownBridgeTransfer)?;
            transfer.state = to;
            transfer.updated_ms = now_ms;
            transfer.updated_seq = seq;
            (transfer.created_ms, transfer.direction, to.is_terminal())
        };
        if terminal {
            self.bridge_pending.remove(&(created_ms, transfer_id));
        }
        Ok(PerpOutcome::BridgeTransfer {
            transfer_id,
            direction,
            state: to,
        })
    }

    fn fail_bridge_transfer(
        &mut self,
        transfer_id: TransferId,
        reason: &str,
        now_ms: u64,
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        if reason.len() > MAX_DECISION_TEXT {
            return Err(PerpErrorCode::InvalidOrder);
        }
        let transfer = self
            .bridge_transfers
            .get(&transfer_id)
            .ok_or(PerpErrorCode::UnknownBridgeTransfer)?;
        if transfer.state == BridgeState::Complete {
            return Err(PerpErrorCode::InvalidBridgeTransition);
        }
        let (created_ms, direction) = {
            let transfer = self
                .bridge_transfers
                .get_mut(&transfer_id)
                .ok_or(PerpErrorCode::UnknownBridgeTransfer)?;
            if transfer.state != BridgeState::Failed {
                transfer.reason = reason.to_string();
                transfer.updated_ms = now_ms;
                transfer.updated_seq = seq;
            }
            transfer.state = BridgeState::Failed;
            (transfer.created_ms, transfer.direction)
        };
        self.bridge_pending.remove(&(created_ms, transfer_id));
        Ok(PerpOutcome::BridgeTransfer {
            transfer_id,
            direction,
            state: BridgeState::Failed,
        })
    }

    fn set_bridge_backing(
        &mut self,
        asset: AssetId,
        spot_escrow: Fixed,
        liability: Fixed,
        reason: &str,
        now_ms: u64,
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        if spot_escrow < Fixed::ZERO || liability < Fixed::ZERO || reason.len() > MAX_DECISION_TEXT
        {
            return Err(PerpErrorCode::InvalidOrder);
        }
        let backed = spot_escrow >= liability;
        self.bridge_backing.insert(
            asset,
            BridgeBacking {
                asset,
                spot_escrow,
                liability,
                backed,
                reason: reason.to_string(),
                updated_ms: now_ms,
                updated_seq: seq,
            },
        );
        Ok(PerpOutcome::BridgeBacking { asset, backed })
    }

    #[allow(clippy::too_many_arguments)]
    fn place_intent(
        &mut self,
        order_id: OrderId,
        client_key: ClientKey,
        user: UserId,
        instrument: InstrumentId,
        side: OrderSide,
        price: Fixed,
        volume: Fixed,
        leverage: u32,
        reduce_only: bool,
        hold_id: HoldId,
        hold_amount: Fixed,
        engine_order: matchengine_raft::order_book::Order,
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        let spec = self
            .instruments
            .get(&instrument)
            .cloned()
            .ok_or(PerpErrorCode::UnknownInstrument)?;
        validate_engine_order(&engine_order, side, price, volume, &spec)?;
        if price <= Fixed::ZERO
            || volume <= Fixed::ZERO
            || volume > spec.max_order
            || hold_amount < Fixed::ZERO
            || leverage == 0
            || leverage > spec.max_leverage
        {
            return Err(PerpErrorCode::InvalidOrder);
        }
        // The client key is the idempotency key. A retry with the same terms
        // returns the existing intent even after the target moved close-only;
        // only a genuinely new order is gated.
        if let Some(existing_id) = self.client_keys.get(&(user, client_key)).copied() {
            let existing = self
                .orders
                .get(&existing_id)
                .copied()
                .ok_or(PerpErrorCode::UnknownOrder)?;
            if existing.instrument != instrument
                || existing.side != side
                || existing.price != price
                || existing.volume != volume
            {
                return Err(PerpErrorCode::DuplicateClientKey);
            }
            let view = self.account_view(user, existing.hold_asset);
            return Ok(PerpOutcome::Intent {
                order_id: existing.id,
                hold_id: existing.hold_id,
                state: existing.state,
                available: view.available,
                held: view.held,
            });
        }
        if self.target_closed(spec.target) && !reduce_only {
            return Err(PerpErrorCode::TargetClosed);
        }
        if !reduce_only && !self.bridge_backed(spec.quote_asset) {
            return Err(PerpErrorCode::BridgeNotBacked);
        }
        if self.orders.contains_key(&order_id) {
            return Err(PerpErrorCode::InvalidOrder);
        }
        if self.available(user, spec.quote_asset) < hold_amount {
            return Err(PerpErrorCode::InsufficientCollateral);
        }
        // A reduce-only order cannot increase exposure, so it posts no
        // initial margin; any positive hold is a fee reserve and is released
        // when the order terminates.
        let required = if reduce_only {
            Fixed::ZERO
        } else {
            let notional = price * volume;
            let Some(required) = spec.initial_margin(notional, leverage) else {
                return Err(PerpErrorCode::InvalidOrder);
            };
            required
        };
        if hold_amount < required {
            return Err(PerpErrorCode::InsufficientCollateral);
        }
        let current = self
            .positions
            .get(&(user, instrument))
            .map_or(Fixed::ZERO, |position| position.size);
        let reserved = self.reserved_reduce_volume(user, instrument, side, order_id);
        if reduce_only
            && (current == Fixed::ZERO
                || current.raw().signum() == side.sign()
                || volume + reserved > current.abs())
        {
            return Err(PerpErrorCode::InvalidOrder);
        }
        let projected = current + Fixed::from_raw(volume.raw() * side.sign());
        if projected.abs() > spec.max_position {
            return Err(PerpErrorCode::PositionLimit);
        }

        self.user_available(user, spec.quote_asset).available -= hold_amount;
        self.user_held(user, spec.quote_asset).held += hold_amount;
        if hold_amount > Fixed::ZERO {
            self.holds.insert(
                hold_id,
                Hold {
                    id: hold_id,
                    user,
                    asset: spec.quote_asset,
                    remaining: hold_amount,
                    order_id: Some(order_id),
                },
            );
        }
        let order = OrderIntent {
            id: order_id,
            client_key,
            user,
            instrument,
            side,
            price,
            volume,
            filled_volume: Fixed::ZERO,
            reduce_only,
            leverage,
            hold_id,
            hold_asset: spec.quote_asset,
            hold_amount,
            state: OrderState::PendingSubmit,
            cancel_pending: false,
            pending_amend: None,
            engine_id: None,
            engine_sequence: None,
            cell: 0,
            decision_id: None,
            engine_order,
            created_seq: seq,
            updated_seq: seq,
        };
        self.orders.insert(order_id, order);
        self.client_keys.insert((user, client_key), order_id);
        self.push_outbox(order_id, OutboxKind::Submit, OutboxState::Pending, seq);
        let view = self.account_view(user, spec.quote_asset);
        Ok(PerpOutcome::Intent {
            order_id,
            hold_id,
            state: OrderState::PendingSubmit,
            available: view.available,
            held: view.held,
        })
    }

    /// Creates a durable mark-price TP/SL condition, reserving its initial
    /// margin and a worst-case fee reserve. A `Last` trigger source is an engine
    /// stop order and is refused here so it cannot bypass the engine log.
    #[allow(clippy::too_many_arguments)]
    fn place_conditional(
        &mut self,
        order_id: OrderId,
        client_key: ClientKey,
        user: UserId,
        instrument: InstrumentId,
        side: OrderSide,
        price: Fixed,
        volume: Fixed,
        leverage: u32,
        reduce_only: bool,
        trigger_kind: TriggerKind,
        trigger_price: Fixed,
        trigger_source: TriggerSource,
        engine_order: matchengine_raft::order_book::Order,
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        let spec = self
            .instruments
            .get(&instrument)
            .cloned()
            .ok_or(PerpErrorCode::UnknownInstrument)?;
        if trigger_source == TriggerSource::Last {
            return Err(PerpErrorCode::TriggerSourceUnsupported);
        }
        validate_engine_order(&engine_order, side, price, volume, &spec)?;
        if price <= Fixed::ZERO
            || trigger_price <= Fixed::ZERO
            || volume <= Fixed::ZERO
            || volume > spec.max_order
            || leverage == 0
            || leverage > spec.max_leverage
        {
            return Err(PerpErrorCode::InvalidOrder);
        }
        if let Some(existing_id) = self
            .conditional_client_keys
            .get(&(user, client_key))
            .copied()
        {
            let existing = self
                .conditionals
                .get(&existing_id)
                .cloned()
                .ok_or(PerpErrorCode::UnknownConditional)?;
            if existing.instrument != instrument
                || existing.side != side
                || existing.price != price
                || existing.volume != volume
                || existing.reduce_only != reduce_only
                || existing.trigger_kind != trigger_kind
                || existing.trigger_price != trigger_price
            {
                return Err(PerpErrorCode::DuplicateClientKey);
            }
            let view = self.account_view(user, existing.hold_asset);
            return Ok(PerpOutcome::Conditional {
                order_id: existing.id,
                hold_id: existing.hold_id,
                state: existing.state,
                available: view.available,
                held: view.held,
            });
        }
        if self.target_closed(spec.target) && !reduce_only {
            return Err(PerpErrorCode::TargetClosed);
        }
        if !reduce_only && !self.bridge_backed(spec.quote_asset) {
            return Err(PerpErrorCode::BridgeNotBacked);
        }
        if self.orders.contains_key(&order_id) || self.conditionals.contains_key(&order_id) {
            return Err(PerpErrorCode::InvalidOrder);
        }

        let notional = price * volume;
        let required = if reduce_only {
            Fixed::ZERO
        } else {
            spec.initial_margin(notional, leverage)
                .ok_or(PerpErrorCode::InvalidOrder)?
        };
        let fee_rate = spec
            .maker_fee_rate
            .raw()
            .max(spec.taker_fee_rate.raw())
            .max(0);
        let hold_amount = required + notional * Fixed::from_raw(fee_rate);
        if self.available(user, spec.quote_asset) < hold_amount {
            return Err(PerpErrorCode::InsufficientCollateral);
        }
        if hold_amount > Fixed::ZERO {
            self.user_available(user, spec.quote_asset).available -= hold_amount;
            self.user_held(user, spec.quote_asset).held += hold_amount;
            self.holds.insert(
                order_id,
                Hold {
                    id: order_id,
                    user,
                    asset: spec.quote_asset,
                    remaining: hold_amount,
                    order_id: Some(order_id),
                },
            );
        }
        let conditional = ConditionalOrder {
            id: order_id,
            client_key,
            user,
            instrument,
            side,
            price,
            volume,
            leverage,
            reduce_only,
            trigger_kind,
            trigger_price,
            trigger_source,
            hold_id: order_id,
            hold_asset: spec.quote_asset,
            hold_amount,
            decision_id: None,
            engine_order,
            state: ConditionalState::Pending,
            created_seq: seq,
            updated_seq: seq,
        };
        self.conditional_index
            .entry(instrument)
            .or_default()
            .insert(TriggerKey::new(&conditional));
        self.conditionals.insert(order_id, conditional);
        self.conditional_client_keys
            .insert((user, client_key), order_id);
        let view = self.account_view(user, spec.quote_asset);
        Ok(PerpOutcome::Conditional {
            order_id,
            hold_id: order_id,
            state: ConditionalState::Pending,
            available: view.available,
            held: view.held,
        })
    }

    fn cancel_conditional(
        &mut self,
        order_id: OrderId,
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        let mut conditional = self
            .conditionals
            .get(&order_id)
            .cloned()
            .ok_or(PerpErrorCode::UnknownConditional)?;
        match conditional.state {
            ConditionalState::Cancelled => {
                let view = self.account_view(conditional.user, conditional.hold_asset);
                return Ok(PerpOutcome::Conditional {
                    order_id,
                    hold_id: conditional.hold_id,
                    state: conditional.state,
                    available: view.available,
                    held: view.held,
                });
            }
            ConditionalState::Triggered => {
                // The trigger already created the order; cancel that instead.
                return Err(PerpErrorCode::InvalidOrder);
            }
            ConditionalState::Pending => {}
        }
        let user = conditional.user;
        let hold_id = conditional.hold_id;
        let hold_asset = conditional.hold_asset;
        if let Some(hold) = self.holds.get(&hold_id).copied() {
            self.release_hold_amount(hold_id, hold.remaining)?;
        }
        self.remove_conditional_index(&conditional);
        conditional.state = ConditionalState::Cancelled;
        conditional.updated_seq = seq;
        self.conditionals.insert(order_id, conditional);
        let view = self.account_view(user, hold_asset);
        Ok(PerpOutcome::Conditional {
            order_id,
            hold_id,
            state: ConditionalState::Cancelled,
            available: view.available,
            held: view.held,
        })
    }

    /// Applies a mark-price TP/SL decision. The decision record and the
    /// submitted order/outbox record are created in the same apply. A stale
    /// mark epoch or position sequence is rejected so the trigger service
    /// re-reads instead of silently acting on old state.
    #[allow(clippy::too_many_arguments)]
    fn trigger_conditional(
        &mut self,
        decision_id: DecisionId,
        order_id: OrderId,
        trigger_kind: TriggerKind,
        position_seq: u64,
        mark_epoch: u64,
        mark: Fixed,
        reason: &str,
        evidence: &str,
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        if reason.len() > MAX_DECISION_TEXT || evidence.len() > MAX_DECISION_TEXT {
            return Err(PerpErrorCode::InvalidOrder);
        }
        let mut conditional = self
            .conditionals
            .get(&order_id)
            .cloned()
            .ok_or(PerpErrorCode::UnknownConditional)?;
        if conditional.trigger_kind != trigger_kind {
            return Err(PerpErrorCode::InvalidOrder);
        }
        match conditional.state {
            ConditionalState::Triggered => {
                if conditional.decision_id == Some(decision_id) {
                    let state = self
                        .orders
                        .get(&order_id)
                        .map_or(OrderState::PendingSubmit, |order| order.state);
                    let view = self.account_view(conditional.user, conditional.hold_asset);
                    return Ok(PerpOutcome::Triggered {
                        decision_id,
                        order_id,
                        state,
                        available: view.available,
                        held: view.held,
                    });
                }
                return Err(PerpErrorCode::DecisionConflict);
            }
            ConditionalState::Cancelled => return Err(PerpErrorCode::InvalidOrder),
            ConditionalState::Pending => {}
        }
        if mark <= Fixed::ZERO || mark_epoch == 0 {
            return Err(PerpErrorCode::InvalidOrder);
        }
        if mark_epoch < self.mark_epoch {
            return Err(PerpErrorCode::StaleMark);
        }
        if !trigger_crossed(
            conditional.trigger_kind,
            conditional.side,
            conditional.trigger_price,
            mark,
        ) {
            return Err(PerpErrorCode::TriggerNotCrossed);
        }
        if conditional.trigger_source != TriggerSource::Mark {
            return Err(PerpErrorCode::TriggerSourceUnsupported);
        }
        let spec = self
            .instruments
            .get(&conditional.instrument)
            .cloned()
            .ok_or(PerpErrorCode::UnknownInstrument)?;
        if self.target_closed(spec.target) && !conditional.reduce_only {
            return Err(PerpErrorCode::TargetClosed);
        }
        if !conditional.reduce_only && !self.bridge_backed(spec.quote_asset) {
            return Err(PerpErrorCode::BridgeNotBacked);
        }

        let position = self
            .positions
            .get(&(conditional.user, conditional.instrument))
            .copied();
        if let Some(position) = position
            && position.is_open()
            && position_seq != 0
            && position.updated_seq != position_seq
        {
            return Err(PerpErrorCode::StalePosition);
        }
        if conditional.reduce_only {
            let Some(position) = position.filter(Position::is_open) else {
                return Err(PerpErrorCode::StalePosition);
            };
            let reserved = self.reserved_reduce_volume(
                conditional.user,
                conditional.instrument,
                conditional.side,
                conditional.id,
            );
            if position.updated_seq != position_seq
                || position.size.raw().signum() == conditional.side.sign()
                || conditional.volume + reserved > position.size.abs()
            {
                return Err(PerpErrorCode::StalePosition);
            }
        } else {
            let current = position.map_or(Fixed::ZERO, |position| position.size);
            let projected =
                current + Fixed::from_raw(conditional.volume.raw() * conditional.side.sign());
            if projected.abs() > spec.max_position {
                return Err(PerpErrorCode::PositionLimit);
            }
        }
        if conditional.hold_amount > Fixed::ZERO
            && self
                .holds
                .get(&conditional.hold_id)
                .is_none_or(|hold| hold.remaining < conditional.hold_amount)
        {
            return Err(PerpErrorCode::InvalidOrder);
        }

        let order = OrderIntent {
            id: conditional.id,
            client_key: conditional.client_key,
            user: conditional.user,
            instrument: conditional.instrument,
            side: conditional.side,
            price: conditional.price,
            volume: conditional.volume,
            filled_volume: Fixed::ZERO,
            reduce_only: conditional.reduce_only,
            leverage: conditional.leverage,
            hold_id: conditional.hold_id,
            hold_asset: conditional.hold_asset,
            hold_amount: conditional.hold_amount,
            state: OrderState::PendingSubmit,
            cancel_pending: false,
            pending_amend: None,
            engine_id: None,
            engine_sequence: None,
            cell: 0,
            decision_id: Some(decision_id),
            engine_order: conditional.engine_order,
            created_seq: seq,
            updated_seq: seq,
        };
        self.orders.insert(order_id, order);
        self.push_outbox(order_id, OutboxKind::Submit, OutboxState::Pending, seq);
        self.remove_conditional_index(&conditional);
        conditional.state = ConditionalState::Triggered;
        conditional.decision_id = Some(decision_id);
        conditional.updated_seq = seq;
        let user = conditional.user;
        let hold_asset = conditional.hold_asset;
        self.conditionals.insert(order_id, conditional);
        self.push_decision(DecisionRecord {
            decision_id,
            order_id,
            user,
            instrument: self
                .conditionals
                .get(&order_id)
                .map_or(0, |conditional| conditional.instrument),
            trigger_kind,
            trigger_price: self
                .conditionals
                .get(&order_id)
                .map_or(Fixed::ZERO, |conditional| conditional.trigger_price),
            position_seq,
            mark_epoch,
            mark,
            reason: reason.to_string(),
            evidence: evidence.to_string(),
            created_seq: seq,
        });
        self.mark_epoch = self.mark_epoch.max(mark_epoch);
        let view = self.account_view(user, hold_asset);
        Ok(PerpOutcome::Triggered {
            decision_id,
            order_id,
            state: OrderState::PendingSubmit,
            available: view.available,
            held: view.held,
        })
    }

    fn set_target_status(
        &mut self,
        target: TargetId,
        close_only: bool,
        reason: &str,
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        if target == 0 || reason.len() > MAX_DECISION_TEXT {
            return Err(PerpErrorCode::InvalidOrder);
        }
        self.target_status.insert(
            target,
            TargetStatus {
                target,
                close_only,
                reason: reason.to_string(),
                updated_seq: seq,
            },
        );
        Ok(PerpOutcome::TargetStatus { target, close_only })
    }

    fn target_closed(&self, target: TargetId) -> bool {
        self.target_status
            .get(&target)
            .is_some_and(|status| status.close_only)
    }

    fn remove_conditional_index(&mut self, conditional: &ConditionalOrder) {
        let empty = if let Some(index) = self.conditional_index.get_mut(&conditional.instrument) {
            index.remove(&TriggerKey::new(conditional));
            index.is_empty()
        } else {
            false
        };
        if empty {
            self.conditional_index.remove(&conditional.instrument);
        }
    }

    fn push_decision(&mut self, record: DecisionRecord) {
        let decision_id = record.decision_id;
        self.decisions.insert(decision_id, record);
        self.decision_queue.push_back(decision_id);
        while self.decision_queue.len() > MAX_DECISIONS {
            if let Some(evicted) = self.decision_queue.pop_front() {
                self.decisions.remove(&evicted);
            }
        }
    }

    /// One cell's side of routed engine events. This is the cross-cell path:
    /// each posting applies to a single local order and carries the fee for the
    /// local role. Same-cell fills still use [`Self::apply_events`] so both
    /// sides remain one atomic state transition.
    fn apply_postings(
        &mut self,
        target: TargetId,
        engine_id: u64,
        cursor: EventId,
        postings: &[PerpPosting],
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        if let Some(existing) = self.engine_cursors.get(&(target, engine_id))
            && cursor < *existing
        {
            return Err(PerpErrorCode::InvalidOrder);
        }
        let mut skipped = 0u32;
        for posting in postings {
            let key = (target, posting.event_id.log_index, posting.event_id.ordinal);
            if self.seen_fills.contains(&key) {
                skipped += 1;
                continue;
            }
            let order_id = *self
                .sequence_orders
                .get(&(target, posting.order_sequence))
                .ok_or(PerpErrorCode::UnknownSequence)?;
            let order = self
                .orders
                .get(&order_id)
                .ok_or(PerpErrorCode::UnknownOrder)?;
            if posting.kind == PerpEventKind::Fill {
                let expected_side = match posting.role {
                    crate::types::PostingRole::Taker => posting.side,
                    crate::types::PostingRole::Maker => posting.side.opposite(),
                };
                if order.side != expected_side
                    || posting.price <= Fixed::ZERO
                    || posting.volume <= Fixed::ZERO
                    || posting.volume > order.open_volume()
                {
                    return Err(PerpErrorCode::InvalidOrder);
                }
            }
        }

        let mut applied = 0u32;
        let mut last = self.engine_cursors.get(&(target, engine_id)).copied();
        for posting in postings {
            let key = (target, posting.event_id.log_index, posting.event_id.ordinal);
            if self.seen_fills.contains(&key) {
                continue;
            }
            applied += 1;
            let order_id = self.sequence_orders[&(target, posting.order_sequence)];
            match posting.kind {
                PerpEventKind::Fill => {
                    self.apply_fill_to_order(
                        order_id,
                        posting.price,
                        posting.volume,
                        posting.fee,
                        seq,
                    )?;
                }
                PerpEventKind::Rested => {
                    if let Some(order) = self.orders.get_mut(&order_id)
                        && !order.state.is_terminal()
                    {
                        order.state = OrderState::Open;
                        order.updated_seq = seq;
                    }
                }
                PerpEventKind::Cancelled | PerpEventKind::Expired => {
                    let state = match posting.kind {
                        PerpEventKind::Cancelled => OrderState::Cancelled,
                        _ => OrderState::Expired,
                    };
                    self.terminate_order(order_id, state, seq)?;
                }
                PerpEventKind::Rejected => {
                    let order = *self
                        .orders
                        .get(&order_id)
                        .ok_or(PerpErrorCode::UnknownOrder)?;
                    if order.state.is_terminal() {
                        // A stale cancel/amend rejection after settlement.
                    } else if matches!(order.state, OrderState::PendingSubmit | OrderState::Unknown)
                    {
                        self.terminate_order(order_id, OrderState::Rejected, seq)?;
                    } else if order.cancel_pending {
                        if let Some(current) = self.orders.get_mut(&order_id) {
                            current.cancel_pending = false;
                            current.updated_seq = seq;
                        }
                        self.mark_outbox(order_id, OutboxKind::Cancel, OutboxState::Dead);
                    }
                }
                PerpEventKind::Triggered => {}
                PerpEventKind::Amended => {
                    let previous_sequence =
                        posting.previous_sequence.unwrap_or(posting.order_sequence);
                    let found = self
                        .sequence_orders
                        .get(&(target, previous_sequence))
                        .copied()
                        .or_else(|| {
                            self.sequence_orders
                                .get(&(target, posting.order_sequence))
                                .copied()
                        });
                    if let Some(order_id) = found {
                        let order = *self
                            .orders
                            .get(&order_id)
                            .ok_or(PerpErrorCode::UnknownOrder)?;
                        if let Some(pending) = order.pending_amend
                            && pending.new_price == posting.price
                            && pending.new_volume == posting.volume
                        {
                            self.confirm_amend(order_id, seq)?;
                        }
                        if posting.order_sequence != previous_sequence {
                            self.bind_order(
                                order_id,
                                engine_id,
                                posting.order_sequence,
                                order.cell,
                                seq,
                            )?;
                        }
                    }
                }
            }
            self.seen_fills.insert(key);
            last = Some(posting.event_id);
        }
        let final_cursor = last.map_or(cursor, |last| last.max(cursor));
        self.engine_cursors
            .insert((target, engine_id), final_cursor);
        Ok(PerpOutcome::PostingsIngested {
            applied,
            skipped,
            cursor: final_cursor,
        })
    }

    fn cancel_intent(&mut self, order_id: OrderId, seq: u64) -> Result<PerpOutcome, PerpErrorCode> {
        let (user, hold_asset) = {
            let order = self
                .orders
                .get_mut(&order_id)
                .ok_or(PerpErrorCode::UnknownOrder)?;
            if order.state.is_terminal() {
                return Err(PerpErrorCode::InvalidOrder);
            }
            if order.pending_amend.is_some() {
                return Err(PerpErrorCode::AmendPending);
            }
            if !order.cancel_pending {
                order.cancel_pending = true;
                order.updated_seq = seq;
            }
            (order.user, order.hold_asset)
        };
        if !self.outbox.contains_key(&(order_id, OutboxKind::Cancel)) {
            self.push_outbox(order_id, OutboxKind::Cancel, OutboxState::Pending, seq);
        }
        let view = self.account_view(user, hold_asset);
        Ok(PerpOutcome::Applied {
            available: view.available,
            held: view.held,
        })
    }

    fn amend_intent(
        &mut self,
        order_id: OrderId,
        new_price: Fixed,
        new_volume: Fixed,
        new_hold_amount: Fixed,
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(PerpErrorCode::UnknownOrder)?;
        if order.state.is_terminal()
            || matches!(order.state, OrderState::PendingSubmit | OrderState::Unknown)
            || order.engine_sequence.is_none()
        {
            return Err(PerpErrorCode::InvalidOrder);
        }
        if order.cancel_pending {
            return Err(PerpErrorCode::InvalidOrder);
        }
        if order.pending_amend.is_some() {
            return Err(PerpErrorCode::AmendPending);
        }
        if new_price <= Fixed::ZERO || new_volume <= Fixed::ZERO || new_hold_amount <= Fixed::ZERO {
            return Err(PerpErrorCode::InvalidOrder);
        }
        let spec = self
            .instruments
            .get(&order.instrument)
            .cloned()
            .ok_or(PerpErrorCode::UnknownInstrument)?;
        if new_volume > spec.max_order {
            return Err(PerpErrorCode::InvalidOrder);
        }
        if self.target_closed(spec.target)
            && !order.reduce_only
            && (new_volume > order.open_volume()
                || new_price * new_volume > order.price * order.open_volume())
        {
            return Err(PerpErrorCode::TargetClosed);
        }
        if !self.bridge_backed(spec.quote_asset)
            && !order.reduce_only
            && (new_volume > order.open_volume()
                || new_price * new_volume > order.price * order.open_volume())
        {
            return Err(PerpErrorCode::BridgeNotBacked);
        }
        let required = if order.reduce_only {
            Fixed::ZERO
        } else {
            let Some(required) = spec.initial_margin(new_price * new_volume, order.leverage) else {
                return Err(PerpErrorCode::InvalidOrder);
            };
            required
        };
        if new_hold_amount < required {
            return Err(PerpErrorCode::InsufficientCollateral);
        }
        let current = self
            .positions
            .get(&(order.user, order.instrument))
            .map_or(Fixed::ZERO, |position| position.size);
        let reserved =
            self.reserved_reduce_volume(order.user, order.instrument, order.side, order.id);
        if order.reduce_only
            && (current == Fixed::ZERO
                || current.raw().signum() == order.side.sign()
                || new_volume + reserved > current.abs())
        {
            return Err(PerpErrorCode::InvalidOrder);
        }
        let projected = current + Fixed::from_raw(new_volume.raw() * order.side.sign());
        if projected.abs() > spec.max_position {
            return Err(PerpErrorCode::PositionLimit);
        }

        let current_hold = self
            .holds
            .get(&order.hold_id)
            .map_or(Fixed::ZERO, |hold| hold.remaining);
        let mut delta_hold = Fixed::ZERO;
        let mut release_pending = Fixed::ZERO;
        if new_hold_amount > current_hold {
            delta_hold = new_hold_amount
                .checked_sub(current_hold)
                .ok_or(PerpErrorCode::InvalidOrder)?;
            if self.available(order.user, order.hold_asset) < delta_hold {
                return Err(PerpErrorCode::InsufficientCollateral);
            }
            self.user_available(order.user, order.hold_asset).available -= delta_hold;
            self.user_held(order.user, order.hold_asset).held += delta_hold;
            if let Some(hold) = self.holds.get_mut(&order.hold_id) {
                hold.remaining = new_hold_amount;
            } else {
                self.holds.insert(
                    order.hold_id,
                    Hold {
                        id: order.hold_id,
                        user: order.user,
                        asset: order.hold_asset,
                        remaining: delta_hold,
                        order_id: Some(order.id),
                    },
                );
            }
        } else if new_hold_amount < current_hold {
            release_pending = current_hold
                .checked_sub(new_hold_amount)
                .ok_or(PerpErrorCode::InvalidOrder)?;
        }

        let order = self
            .orders
            .get_mut(&order_id)
            .ok_or(PerpErrorCode::UnknownOrder)?;
        order.pending_amend = Some(PendingAmend {
            new_price,
            new_volume,
            target_hold: new_hold_amount,
            previous_price: order.price,
            previous_volume: order.volume,
            previous_hold: current_hold,
            delta_hold,
            release_pending,
        });
        order.updated_seq = seq;
        let user = order.user;
        let asset = order.hold_asset;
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
        let view = self.account_view(user, asset);
        Ok(PerpOutcome::Applied {
            available: view.available,
            held: view.held,
        })
    }

    fn confirm_amend(&mut self, order_id: OrderId, seq: u64) -> Result<PerpOutcome, PerpErrorCode> {
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(PerpErrorCode::UnknownOrder)?;
        let Some(pending) = order.pending_amend else {
            self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
            let view = self.account_view(order.user, order.hold_asset);
            return Ok(PerpOutcome::Applied {
                available: view.available,
                held: view.held,
            });
        };
        if pending.release_pending > Fixed::ZERO {
            let remaining = self
                .holds
                .get(&order.hold_id)
                .map_or(Fixed::ZERO, |hold| hold.remaining);
            self.release_hold_amount(order.hold_id, pending.release_pending.min(remaining))?;
        }
        let (user, asset) = {
            let order = self
                .orders
                .get_mut(&order_id)
                .ok_or(PerpErrorCode::UnknownOrder)?;
            order.price = pending.new_price;
            order.volume = Fixed::from_raw(
                order
                    .filled_volume
                    .raw()
                    .checked_add(pending.new_volume.raw())
                    .ok_or(PerpErrorCode::InvalidOrder)?,
            );
            order.hold_amount = pending.target_hold;
            order.pending_amend = None;
            order.updated_seq = seq;
            (order.user, order.hold_asset)
        };
        self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
        let view = self.account_view(user, asset);
        Ok(PerpOutcome::Applied {
            available: view.available,
            held: view.held,
        })
    }

    fn ack_amend_dispatch(
        &mut self,
        order_id: OrderId,
        _seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(PerpErrorCode::UnknownOrder)?;
        self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
        let view = self.account_view(order.user, order.hold_asset);
        Ok(PerpOutcome::Applied {
            available: view.available,
            held: view.held,
        })
    }

    fn reject_amend(&mut self, order_id: OrderId, seq: u64) -> Result<PerpOutcome, PerpErrorCode> {
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(PerpErrorCode::UnknownOrder)?;
        let Some(pending) = order.pending_amend else {
            self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Dead);
            let view = self.account_view(order.user, order.hold_asset);
            return Ok(PerpOutcome::Applied {
                available: view.available,
                held: view.held,
            });
        };
        if pending.delta_hold > Fixed::ZERO {
            let remaining = self
                .holds
                .get(&order.hold_id)
                .map_or(Fixed::ZERO, |hold| hold.remaining);
            self.release_hold_amount(order.hold_id, pending.delta_hold.min(remaining))?;
        }
        let (user, asset) = {
            let order = self
                .orders
                .get_mut(&order_id)
                .ok_or(PerpErrorCode::UnknownOrder)?;
            order.hold_amount = pending.previous_hold;
            order.pending_amend = None;
            order.updated_seq = seq;
            (order.user, order.hold_asset)
        };
        self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Dead);
        let view = self.account_view(user, asset);
        Ok(PerpOutcome::Applied {
            available: view.available,
            held: view.held,
        })
    }

    fn bind_order(
        &mut self,
        order_id: OrderId,
        engine_id: u64,
        engine_sequence: u64,
        cell: u32,
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        let instrument = self
            .orders
            .get(&order_id)
            .ok_or(PerpErrorCode::UnknownOrder)?
            .instrument;
        let user = self
            .orders
            .get(&order_id)
            .ok_or(PerpErrorCode::UnknownOrder)?
            .user;
        let target = self
            .instruments
            .get(&instrument)
            .ok_or(PerpErrorCode::UnknownInstrument)?
            .target;
        let order = self
            .orders
            .get_mut(&order_id)
            .ok_or(PerpErrorCode::UnknownOrder)?;
        if order.state.is_terminal() {
            return Err(PerpErrorCode::InvalidOrder);
        }
        if let Some(existing) = self.sequence_orders.get(&(target, engine_sequence))
            && *existing != order_id
        {
            return Err(PerpErrorCode::InvalidOrder);
        }
        let previous_sequence = order.engine_sequence;
        order.engine_id = Some(engine_id);
        order.engine_sequence = Some(engine_sequence);
        order.cell = cell;
        order.state = OrderState::Open;
        order.updated_seq = seq;
        if let Some(previous) = previous_sequence
            && previous != engine_sequence
        {
            self.sequence_orders.remove(&(target, previous));
        }
        self.sequence_orders
            .insert((target, engine_sequence), order_id);
        self.record_binding(target, engine_sequence, order_id, user, cell);
        self.mark_outbox(order_id, OutboxKind::Submit, OutboxState::Done);
        Ok(PerpOutcome::Bound {
            order_id,
            engine_sequence,
        })
    }

    /// Appends the replicated sequence→cell binding the D21 router replays.
    fn record_binding(
        &mut self,
        target: TargetId,
        engine_sequence: u64,
        order_id: OrderId,
        user: UserId,
        cell: u32,
    ) {
        self.router_seq += 1;
        let binding = RouterBinding {
            target,
            engine_sequence,
            order_id,
            user,
            cell,
            seq: self.router_seq,
        };
        self.bindings.insert((target, engine_sequence), binding);
        self.binding_log.push_back(binding);
        while self.binding_log.len() > MAX_BINDINGS {
            if let Some(evicted) = self.binding_log.pop_front() {
                self.bindings
                    .remove(&(evicted.target, evicted.engine_sequence));
            }
        }
    }

    fn terminate_order(
        &mut self,
        order_id: OrderId,
        state: OrderState,
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        let order = self
            .orders
            .get(&order_id)
            .copied()
            .ok_or(PerpErrorCode::UnknownOrder)?;
        if order.state.is_terminal() {
            return Err(PerpErrorCode::InvalidOrder);
        }
        self.release_hold(&order);
        if let Some(sequence) = order.engine_sequence {
            let target = self
                .instruments
                .get(&order.instrument)
                .map_or(order.instrument as TargetId, |spec| spec.target);
            self.sequence_orders.remove(&(target, sequence));
        }
        {
            let order = self.orders.get_mut(&order_id).expect("checked");
            order.state = state;
            order.cancel_pending = false;
            order.pending_amend = None;
            order.updated_seq = seq;
        }
        self.mark_outbox(order_id, OutboxKind::Submit, OutboxState::Done);
        self.mark_outbox(order_id, OutboxKind::Cancel, OutboxState::Done);
        self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
        if self
            .active_liquidations
            .get(&(order.user, order.instrument))
            == Some(&order_id)
        {
            self.active_liquidations
                .remove(&(order.user, order.instrument));
        }
        let view = self.account_view(order.user, order.hold_asset);
        Ok(PerpOutcome::Applied {
            available: view.available,
            held: view.held,
        })
    }

    fn apply_events(
        &mut self,
        target: TargetId,
        _engine_id: u64,
        events: &[PerpEvent],
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        // Validate the page before mutating anything. A page is one Raft entry;
        // a partial apply would leave the cursor ambiguous.
        let mut skipped = 0u32;
        for event in events {
            let key = (target, event.event_id.log_index, event.event_id.ordinal);
            if self.seen_fills.contains(&key) {
                skipped += 1;
                continue;
            }
            match event.kind {
                PerpEventKind::Fill => {
                    let taker = *self
                        .sequence_orders
                        .get(&(target, event.order_sequence))
                        .ok_or(PerpErrorCode::UnknownSequence)?;
                    let maker_sequence = event
                        .counterparty_sequence
                        .ok_or(PerpErrorCode::UnknownSequence)?;
                    let maker = *self
                        .sequence_orders
                        .get(&(target, maker_sequence))
                        .ok_or(PerpErrorCode::UnknownSequence)?;
                    if self.orders[&taker].side != event.side {
                        return Err(PerpErrorCode::InvalidOrder);
                    }
                    if event.price <= Fixed::ZERO
                        || event.volume <= Fixed::ZERO
                        || event.volume > self.orders[&taker].open_volume()
                        || event.volume > self.orders[&maker].open_volume()
                    {
                        return Err(PerpErrorCode::InvalidOrder);
                    }
                }
                PerpEventKind::Cancelled
                | PerpEventKind::Rejected
                | PerpEventKind::Expired
                | PerpEventKind::Rested
                | PerpEventKind::Triggered => {
                    // An unbound lifecycle event belongs to an engine order
                    // this ledger never tracked (for example an order placed
                    // before a roll or a cancel for an already-evicted
                    // sequence). It carries no postings; ignore it and advance
                    // the cursor. A fill for an unbound sequence still blocks
                    // above because it would change a position.
                }
                PerpEventKind::Amended => {
                    // The previous or the new sequence may be the bound one;
                    // an amend for a never-bound order carries no postings and
                    // is ignored by the apply pass.
                }
            }
        }

        let mut applied = 0u32;
        let mut cursor = self.engine_cursors.get(&(target, _engine_id)).copied();
        for event in events {
            let key = (target, event.event_id.log_index, event.event_id.ordinal);
            if self.seen_fills.contains(&key) {
                continue;
            }
            applied += 1;
            match event.kind {
                PerpEventKind::Fill => {
                    let taker = self.sequence_orders[&(target, event.order_sequence)];
                    let maker_sequence = event.counterparty_sequence.expect("validated");
                    let maker = self.sequence_orders[&(target, maker_sequence)];
                    self.apply_fill_to_order(
                        taker,
                        event.price,
                        event.volume,
                        event.taker_fee,
                        seq,
                    )?;
                    self.apply_fill_to_order(
                        maker,
                        event.price,
                        event.volume,
                        event.maker_fee,
                        seq,
                    )?;
                }
                PerpEventKind::Rested => {
                    if let Some(&order_id) =
                        self.sequence_orders.get(&(target, event.order_sequence))
                        && let Some(order) = self.orders.get_mut(&order_id)
                        && !order.state.is_terminal()
                    {
                        order.state = OrderState::Open;
                        order.updated_seq = seq;
                    }
                }
                PerpEventKind::Cancelled | PerpEventKind::Expired => {
                    if let Some(&order_id) =
                        self.sequence_orders.get(&(target, event.order_sequence))
                    {
                        let state = match event.kind {
                            PerpEventKind::Cancelled => OrderState::Cancelled,
                            _ => OrderState::Expired,
                        };
                        self.terminate_order(order_id, state, seq)?;
                    }
                }
                PerpEventKind::Rejected => {
                    let Some(&order_id) = self.sequence_orders.get(&(target, event.order_sequence))
                    else {
                        // Unbound rejection: no postings, advance the cursor.
                        self.seen_fills.insert(key);
                        cursor = Some(event.event_id);
                        continue;
                    };
                    let order = *self
                        .orders
                        .get(&order_id)
                        .ok_or(PerpErrorCode::UnknownOrder)?;
                    if order.state.is_terminal() {
                        // A stale cancel/amend rejection after the order
                        // already settled has no postings.
                    } else if matches!(order.state, OrderState::PendingSubmit | OrderState::Unknown)
                    {
                        self.terminate_order(order_id, OrderState::Rejected, seq)?;
                    } else {
                        // The order was already live, so this rejection
                        // belongs to a refused cancel; the resting order stays
                        // open and the cancel outbox record is retired.
                        if order.cancel_pending {
                            if let Some(current) = self.orders.get_mut(&order_id) {
                                current.cancel_pending = false;
                                current.updated_seq = seq;
                            }
                            self.mark_outbox(order_id, OutboxKind::Cancel, OutboxState::Dead);
                        }
                    }
                }
                PerpEventKind::Triggered => {}
                PerpEventKind::Amended => {
                    let previous_sequence = event.previous_sequence.unwrap_or(event.order_sequence);
                    let order_id = match self.sequence_orders.get(&(target, previous_sequence)) {
                        Some(order_id) => Some(*order_id),
                        None => self
                            .sequence_orders
                            .get(&(target, event.order_sequence))
                            .copied(),
                    };
                    if let Some(order_id) = order_id {
                        let order = *self
                            .orders
                            .get(&order_id)
                            .ok_or(PerpErrorCode::UnknownOrder)?;
                        if let Some(pending) = order.pending_amend {
                            // Confirm only the matching pending amend. A
                            // dispatcher/BFF may already have confirmed a
                            // later amend before the ingestor consumes this
                            // event; the stale event is already reflected.
                            if pending.new_price == event.price
                                && pending.new_volume == event.volume
                            {
                                self.confirm_amend(order_id, seq)?;
                            }
                        }
                        if event.order_sequence != previous_sequence {
                            let cell = self.orders.get(&order_id).map_or(0, |order| order.cell);
                            self.bind_order(order_id, _engine_id, event.order_sequence, cell, seq)?;
                        }
                    }
                }
            }
            self.seen_fills.insert(key);
            cursor = Some(event.event_id);
        }
        if let Some(cursor) = cursor {
            let cursor = self
                .engine_cursors
                .get(&(target, _engine_id))
                .copied()
                .map_or(cursor, |existing| existing.max(cursor));
            self.engine_cursors.insert((target, _engine_id), cursor);
        }
        Ok(PerpOutcome::Ingested {
            applied,
            skipped,
            cursor: cursor.unwrap_or(EventId {
                log_index: 0,
                ordinal: 0,
            }),
        })
    }

    fn apply_fill_to_order(
        &mut self,
        order_id: OrderId,
        price: Fixed,
        volume: Fixed,
        fee: Fixed,
        seq: u64,
    ) -> Result<(), PerpErrorCode> {
        let (
            user,
            instrument,
            side,
            quote_asset,
            leverage,
            hold_id,
            order_full,
            decision_id,
            reduce_only,
        ) = {
            let order = self
                .orders
                .get_mut(&order_id)
                .ok_or(PerpErrorCode::UnknownOrder)?;
            if order.filled_volume + volume > order.volume {
                return Err(PerpErrorCode::InvalidOrder);
            }
            order.filled_volume += volume;
            order.state = if order.filled_volume >= order.volume {
                OrderState::Filled
            } else {
                OrderState::PartiallyFilled
            };
            order.updated_seq = seq;
            let spec = self
                .instruments
                .get(&order.instrument)
                .ok_or(PerpErrorCode::UnknownInstrument)?;
            (
                order.user,
                order.instrument,
                order.side,
                spec.quote_asset,
                order.leverage,
                order.hold_id,
                order.state == OrderState::Filled,
                order.decision_id,
                order.reduce_only,
            )
        };

        let spec = self
            .instruments
            .get(&instrument)
            .cloned()
            .ok_or(PerpErrorCode::UnknownInstrument)?;
        let old = self
            .positions
            .get(&(user, instrument))
            .copied()
            .unwrap_or_else(|| Position::empty(user, instrument));
        // A reduce-only fill must never flip the position. Placement reserves
        // sibling reduce-only volume, but a normal opposite fill or a missing
        // reservation after failover can still shrink the position first.
        // Reject the event rather than opening unintended exposure; the
        // ingestor's target gate makes the divergence explicit.
        if reduce_only
            && (old.size == Fixed::ZERO
                || old.size.raw().signum() == side.sign()
                || volume > old.size.abs())
        {
            return Err(PerpErrorCode::InvalidOrder);
        }
        let old_abs = old.size.abs();
        let signed = Fixed::from_raw(volume.raw() * side.sign());
        let close_qty = if old.size != Fixed::ZERO && (old.size.raw() > 0) != (signed.raw() > 0) {
            old_abs.min(volume)
        } else {
            Fixed::ZERO
        };
        let open_qty = volume - close_qty;
        let new_size = old.size + signed;
        let new_abs = new_size.abs();
        let current_funding = self
            .funding
            .get(&instrument)
            .map_or(Fixed::ZERO, |funding| funding.index);
        // A fill settles the position's accrued funding before changing its
        // size, so a close cannot escape the epoch and the remaining quantity
        // carries a current funding basis.
        let accrued_funding = if old.size != Fixed::ZERO {
            old.size * (current_funding - old.funding_index)
        } else {
            Fixed::ZERO
        };
        let liquidation = decision_id
            .and_then(|decision_id| self.decisions.get(&decision_id))
            .filter(|decision| decision.trigger_kind == TriggerKind::Liquidate)
            .cloned();
        let settlement_price = liquidation
            .as_ref()
            .map_or(price, |decision| decision.trigger_price);
        let pnl_at = |close_price: Fixed| {
            if close_qty > Fixed::ZERO {
                if old.size.raw() > 0 {
                    (close_price - old.entry_price) * close_qty
                } else {
                    (old.entry_price - close_price) * close_qty
                }
            } else {
                Fixed::ZERO
            }
        };
        let actual_realized = pnl_at(price);
        let realized = if settlement_price > Fixed::ZERO {
            pnl_at(settlement_price)
        } else {
            actual_realized
        };
        let entry_price = if new_size == Fixed::ZERO {
            Fixed::ZERO
        } else if close_qty == old_abs && open_qty > Fixed::ZERO {
            price
        } else if close_qty == Fixed::ZERO && open_qty > Fixed::ZERO {
            let old_notional = old.entry_price * old_abs;
            (old_notional + price * open_qty) / new_abs
        } else {
            old.entry_price
        };
        let margin_after_funding = if accrued_funding != Fixed::ZERO {
            self.settle_funding_margin(user, instrument, current_funding, accrued_funding)
        } else {
            old.margin
        };
        let released_margin = if close_qty > Fixed::ZERO && old_abs > Fixed::ZERO {
            if new_size == Fixed::ZERO {
                // A full close releases the whole claim. The proportional
                // division below can lose low digits and leave unclaimed dust
                // in `held` (caught by `validate`).
                margin_after_funding
            } else {
                margin_after_funding * close_qty / old_abs
            }
        } else {
            Fixed::ZERO
        };
        let margin_target = if open_qty > Fixed::ZERO {
            let denom = Fixed::from_units(i128::from(leverage.max(1)));
            price * open_qty / denom
        } else {
            Fixed::ZERO
        };
        let mut new_margin = margin_after_funding - released_margin;
        if new_size == Fixed::ZERO {
            new_margin = Fixed::ZERO;
        }

        {
            let position = self
                .positions
                .entry((user, instrument))
                .or_insert_with(|| Position::empty(user, instrument));
            position.size = new_size;
            position.entry_price = entry_price;
            position.realized_pnl += realized;
            position.margin = new_margin;
            position.funding_index = current_funding;
            position.updated_seq = seq;
            position.state = if new_size == Fixed::ZERO {
                PositionState::Closed
            } else {
                PositionState::Open
            };
        }

        if released_margin > Fixed::ZERO {
            self.release_position_margin(user, quote_asset, released_margin);
        }
        if realized != Fixed::ZERO {
            self.settle_pnl(user, quote_asset, realized);
        }
        if liquidation.is_some()
            && let Some(decision_id) = decision_id
        {
            self.settle_liquidation_delta(
                instrument,
                quote_asset,
                actual_realized,
                realized,
                price,
                close_qty,
                decision_id,
                order_id,
                seq,
            );
        }
        if fee != Fixed::ZERO {
            self.charge_fee_from_hold(user, quote_asset, hold_id, fee);
        }
        if margin_target > Fixed::ZERO {
            let taken = self.take_margin(user, quote_asset, hold_id, margin_target);
            if taken > Fixed::ZERO
                && let Some(position) = self.positions.get_mut(&(user, instrument))
            {
                position.margin += taken;
            }
        }

        let new_margin = self
            .positions
            .get(&(user, instrument))
            .map_or(Fixed::ZERO, |position| position.margin);
        let liq = liquidation_price(entry_price, new_size, new_margin, &spec);
        if let Some(position) = self.positions.get_mut(&(user, instrument)) {
            position.liquidation_price = liq;
        }

        if old.size != Fixed::ZERO
            && old.liquidation_price > Fixed::ZERO
            && let Some(index) = self.risk_index.get_mut(&instrument)
        {
            index.remove(old.liquidation_price, old.size, user);
            if index.is_empty() {
                self.risk_index.remove(&instrument);
            }
        }
        if new_size != Fixed::ZERO && liq > Fixed::ZERO {
            self.risk_index
                .entry(instrument)
                .or_default()
                .insert(liq, new_size, user);
        }

        let old_abs_i = old_abs;
        let new_abs_i = new_abs;
        *self.open_interest.entry(instrument).or_insert(Fixed::ZERO) += new_abs_i - old_abs_i;
        if self
            .open_interest
            .get(&instrument)
            .is_some_and(|value| *value <= Fixed::ZERO)
        {
            self.open_interest.remove(&instrument);
        }
        match (old_abs_i == Fixed::ZERO, new_abs_i == Fixed::ZERO) {
            (true, false) => {
                *self.position_counts.entry(instrument).or_insert(0) += 1;
            }
            (false, true) => {
                if let Some(count) = self.position_counts.get_mut(&instrument) {
                    *count = count.saturating_sub(1);
                }
            }
            _ => {}
        }
        if new_abs_i == Fixed::ZERO {
            if let Some(users) = self.instrument_positions.get_mut(&instrument) {
                users.remove(&user);
            }
        } else {
            self.instrument_positions
                .entry(instrument)
                .or_default()
                .insert(user);
        }

        if order_full && let Some(order) = self.orders.get(&order_id).copied() {
            self.release_hold(&order);
            if self
                .active_liquidations
                .get(&(order.user, order.instrument))
                == Some(&order_id)
            {
                self.active_liquidations
                    .remove(&(order.user, order.instrument));
            }
        }
        Ok(())
    }

    fn release_hold_amount(&mut self, hold_id: HoldId, amount: Fixed) -> Result<(), PerpErrorCode> {
        if amount <= Fixed::ZERO {
            return Ok(());
        }
        let Some(hold) = self.holds.get(&hold_id).copied() else {
            return Err(PerpErrorCode::InvalidOrder);
        };
        if hold.remaining < amount {
            return Err(PerpErrorCode::InvalidOrder);
        }
        let remaining = hold.remaining - amount;
        if remaining <= Fixed::ZERO {
            self.holds.remove(&hold_id);
        } else if let Some(stored) = self.holds.get_mut(&hold_id) {
            stored.remaining = remaining;
        }
        self.user_available(hold.user, hold.asset).available += amount;
        self.user_held(hold.user, hold.asset).held -= amount;
        Ok(())
    }

    /// Consume `amount` from an order hold. The remaining hold claim is
    /// removed, but the user's held bucket is left untouched: funds consumed
    /// here are transferred to a position margin claim and remain held until
    /// that claim is released. Fee callers move the consumed amount out of
    /// `held` themselves.
    fn take_hold(&mut self, hold_id: HoldId, amount: Fixed) -> Fixed {
        let Some(hold) = self.holds.get(&hold_id) else {
            return Fixed::ZERO;
        };
        let take = hold.remaining.min(amount);
        if take <= Fixed::ZERO {
            return Fixed::ZERO;
        }
        if let Some(hold) = self.holds.get_mut(&hold_id) {
            hold.remaining -= take;
        }
        if self
            .holds
            .get(&hold_id)
            .is_some_and(|hold| hold.remaining <= Fixed::ZERO)
        {
            self.holds.remove(&hold_id);
        }
        take
    }

    /// Move fill margin out of the order hold and, if a price improvement
    /// makes the fill notional exceed the hold (a marketable sell above its
    /// limit), top up from available collateral. The top-up moves available
    /// into the user's held bucket so the asset still sums to zero.
    fn take_margin(
        &mut self,
        user: UserId,
        asset: AssetId,
        hold_id: HoldId,
        amount: Fixed,
    ) -> Fixed {
        let from_hold = self.take_hold(hold_id, amount);
        let rest = amount - from_hold;
        if rest <= Fixed::ZERO {
            return from_hold;
        }
        let take = rest.min(self.available(user, asset).max(Fixed::ZERO));
        if take > Fixed::ZERO {
            self.user_available(user, asset).available -= take;
            self.user_held(user, asset).held += take;
        }
        from_hold + take
    }

    fn charge_fee_from_hold(
        &mut self,
        user: UserId,
        asset: AssetId,
        hold_id: HoldId,
        amount: Fixed,
    ) {
        if amount <= Fixed::ZERO {
            return;
        }
        let from_hold = self.take_hold(hold_id, amount);
        if from_hold > Fixed::ZERO {
            self.user_held(user, asset).held -= from_hold;
        }
        let rest = amount - from_hold;
        if rest > Fixed::ZERO {
            self.user_available(user, asset).available -= rest;
        }
        self.accounts
            .entry(AccountKey::fee(asset))
            .or_default()
            .available += amount;
    }

    fn release_position_margin(&mut self, user: UserId, asset: AssetId, amount: Fixed) {
        if amount <= Fixed::ZERO {
            return;
        }
        self.user_available(user, asset).available += amount;
        self.user_held(user, asset).held -= amount;
    }

    pub fn position_risk(
        &self,
        user: UserId,
        instrument: InstrumentId,
        mark: Fixed,
    ) -> Option<PositionRisk> {
        let position = *self.positions.get(&(user, instrument))?;
        if position.size == Fixed::ZERO {
            return None;
        }
        let spec = self.instruments.get(&instrument)?;
        let mark = if mark > Fixed::ZERO {
            mark
        } else {
            self.mark_checkpoint
                .get(&instrument)
                .map_or(position.entry_price, |point| point.mark)
        };
        let unrealized_pnl = if position.size.raw() > 0 {
            (mark - position.entry_price) * position.size
        } else {
            (position.entry_price - mark) * position.size.abs()
        };
        let accrued_funding = self
            .funding
            .get(&instrument)
            .map_or(Fixed::ZERO, |funding| {
                position.size * (funding.index - position.funding_index)
            });
        let equity = position.margin + unrealized_pnl - accrued_funding;
        let maintenance_margin =
            mark * position.size.abs() * spec.maintenance_margin_rate(mark * position.size.abs());
        let health = if maintenance_margin > Fixed::ZERO {
            equity / maintenance_margin
        } else {
            Fixed::ZERO
        };
        let adl_rank = if position.margin > Fixed::ZERO {
            unrealized_pnl.abs() / position.margin
        } else {
            Fixed::ZERO
        };
        Some(PositionRisk {
            user,
            instrument,
            size: position.size,
            entry_price: position.entry_price,
            margin: position.margin,
            mark,
            equity,
            unrealized_pnl,
            maintenance_margin,
            health,
            liquidation_price: position.liquidation_price,
            adl_rank,
        })
    }

    /// Positions whose liquidation price the supplied mark has crossed,
    /// nearest to the mark first. Longs are liquidatable at or below their
    /// liquidation price; shorts at or above it. `mark == 0` uses the last
    /// replicated checkpoint.
    pub fn liquidation_candidates(
        &self,
        instrument: InstrumentId,
        mark: Fixed,
        limit: usize,
    ) -> Vec<PositionRisk> {
        let Some(index) = self.risk_index.get(&instrument) else {
            return Vec::new();
        };
        let mark = if mark > Fixed::ZERO {
            mark
        } else {
            match self.mark_checkpoint.get(&instrument) {
                Some(point) => point.mark,
                None => return Vec::new(),
            }
        };
        if mark <= Fixed::ZERO {
            return Vec::new();
        }
        let limit = limit.clamp(1, 4096);
        let mut longs = Vec::new();
        for (&(_price, user), ()) in index.longs.range((mark, UserId::MIN)..) {
            if longs.len() >= limit {
                break;
            }
            if let Some(risk) = self.position_risk(user, instrument, mark) {
                longs.push(risk);
            }
        }
        let mut shorts = Vec::new();
        for (&(_price, user), ()) in index.shorts.range(..=(mark, UserId::MAX)).rev() {
            if shorts.len() >= limit {
                break;
            }
            if let Some(risk) = self.position_risk(user, instrument, mark) {
                shorts.push(risk);
            }
        }

        let mut out = Vec::with_capacity(limit);
        let (mut long, mut short) = (0usize, 0usize);
        while out.len() < limit {
            let take_long = match (longs.get(long), shorts.get(short)) {
                (Some(left), Some(right)) => {
                    let left_gap = (left.liquidation_price - mark).abs();
                    let right_gap = (right.liquidation_price - mark).abs();
                    left_gap < right_gap || (left_gap == right_gap && left.user <= right.user)
                }
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            if take_long {
                out.push(longs[long]);
                long += 1;
            } else {
                out.push(shorts[short]);
                short += 1;
            }
        }
        out
    }

    fn begin_funding_sweep(
        &mut self,
        instrument: InstrumentId,
        epoch: u64,
        index: Fixed,
        _timestamp_ms: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        let spec = self
            .instruments
            .get(&instrument)
            .ok_or(PerpErrorCode::UnknownInstrument)?;
        let interval = spec.funding_interval_ms;
        let cap = spec.funding_rate_cap;
        if index < Fixed::ZERO {
            return Err(PerpErrorCode::InvalidOrder);
        }
        // A new epoch cannot start while an earlier sweep still has positions
        // to settle; otherwise the abandoned epoch would be unpayable.
        if self
            .funding_sweeps
            .iter()
            .any(|((swept, _), sweep)| *swept == instrument && !sweep.done)
        {
            return Err(PerpErrorCode::StaleFunding);
        }
        let funding = self
            .funding
            .entry(instrument)
            .or_insert_with(|| FundingState::new(interval, cap));
        if epoch <= funding.epoch {
            return Err(PerpErrorCode::StaleFunding);
        }
        funding.epoch = epoch;
        funding.index = index;
        self.funding_sweeps.insert(
            (instrument, epoch),
            FundingSweep {
                instrument,
                epoch,
                index,
                cursor: None,
                last_chunk: 0,
                settled: 0,
                done: false,
            },
        );
        Ok(PerpOutcome::Funding {
            instrument,
            epoch,
            settled: 0,
            done: false,
        })
    }

    fn settle_funding_chunk(
        &mut self,
        instrument: InstrumentId,
        epoch: u64,
        chunk_id: u64,
        index: Fixed,
        max_positions: u32,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        let current = self
            .funding
            .get(&instrument)
            .ok_or(PerpErrorCode::UnknownInstrument)?;
        if current.epoch != epoch {
            return Err(PerpErrorCode::StaleFunding);
        }
        let sweep_key = (instrument, epoch);
        let mut sweep = *self
            .funding_sweeps
            .get(&sweep_key)
            .ok_or(PerpErrorCode::StaleFunding)?;
        if sweep.done {
            return Ok(PerpOutcome::Funding {
                instrument,
                epoch,
                settled: sweep.settled,
                done: true,
            });
        }
        if sweep.index != index {
            return Err(PerpErrorCode::StaleFunding);
        }
        if chunk_id <= sweep.last_chunk {
            return Ok(PerpOutcome::Funding {
                instrument,
                epoch,
                settled: sweep.settled,
                done: false,
            });
        }
        let max_positions = max_positions.clamp(1, 10_000) as usize;
        let users: Vec<UserId> = self
            .instrument_positions
            .get(&instrument)
            .map(|set| {
                let lower = sweep
                    .cursor
                    .map_or(std::ops::Bound::Unbounded, std::ops::Bound::Excluded);
                set.range((lower, std::ops::Bound::Unbounded))
                    .take(max_positions)
                    .copied()
                    .collect()
            })
            .unwrap_or_default();
        if users.is_empty() {
            sweep.done = true;
            self.funding_sweeps.insert(sweep_key, sweep);
            return Ok(PerpOutcome::Funding {
                instrument,
                epoch,
                settled: sweep.settled,
                done: true,
            });
        }
        let spec = self
            .instruments
            .get(&instrument)
            .cloned()
            .ok_or(PerpErrorCode::UnknownInstrument)?;
        for user in &users {
            let Some(position) = self.positions.get(&(*user, instrument)).copied() else {
                continue;
            };
            let accrued = position.size * (index - position.funding_index);
            if accrued != Fixed::ZERO {
                if position.liquidation_price > Fixed::ZERO
                    && let Some(risk) = self.risk_index.get_mut(&instrument)
                {
                    risk.remove(position.liquidation_price, position.size, *user);
                }
                let margin = self.settle_funding_margin(*user, instrument, index, accrued);
                let liquidation =
                    liquidation_price(position.entry_price, position.size, margin, &spec);
                if let Some(updated) = self.positions.get_mut(&(*user, instrument)) {
                    updated.liquidation_price = liquidation;
                }
                if liquidation > Fixed::ZERO {
                    self.risk_index.entry(instrument).or_default().insert(
                        liquidation,
                        position.size,
                        *user,
                    );
                }
                sweep.settled += 1;
            }
            sweep.cursor = Some(*user);
        }
        sweep.last_chunk = chunk_id;
        // A short page means the ordered user set is exhausted; save the
        // caller one empty round trip.
        sweep.done = users.len() < max_positions;
        self.funding_sweeps.insert(sweep_key, sweep);
        Ok(PerpOutcome::Funding {
            instrument,
            epoch,
            settled: sweep.settled,
            done: sweep.done,
        })
    }

    fn end_funding_sweep(
        &mut self,
        instrument: InstrumentId,
        epoch: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        let Some(sweep) = self.funding_sweeps.get_mut(&(instrument, epoch)) else {
            return Err(PerpErrorCode::StaleFunding);
        };
        sweep.done = true;
        let settled = sweep.settled;
        // Funding payers are capped at their isolated margin, so a sweep can
        // leave the zero-sum funding account short. Cover that shortfall from
        // the insurance pool/ADL/socialized loss at the sweep boundary.
        if let Some(spec) = self.instruments.get(&instrument).cloned() {
            let quote = spec.quote_asset;
            let shortfall = self
                .accounts
                .get(&AccountKey::funding(quote))
                .map_or(Fixed::ZERO, |buckets| buckets.available);
            if shortfall < Fixed::ZERO {
                let mark = self
                    .mark_checkpoint
                    .get(&instrument)
                    .map_or(Fixed::ZERO, |point| point.mark);
                let decision_id = funding_shortfall_decision_id(instrument, epoch);
                let _ = self.absorb_shortfall(
                    instrument,
                    quote,
                    -shortfall,
                    mark,
                    AccountKey::funding(quote),
                    decision_id,
                    0,
                    self.seq,
                );
            }
        }
        Ok(PerpOutcome::Funding {
            instrument,
            epoch,
            settled,
            done: true,
        })
    }

    /// Start a mark-price liquidation. Validation uses the supplied mark and
    /// position sequence; the ledger never re-evaluates the decision against a
    /// later mark. The reduce-only market order and its outbox record are
    /// created in the same apply.
    #[allow(clippy::too_many_arguments)]
    fn start_liquidation(
        &mut self,
        decision_id: DecisionId,
        user: UserId,
        instrument: InstrumentId,
        position_seq: u64,
        volume: Fixed,
        mark_epoch: u64,
        mark: Fixed,
        reason: &str,
        evidence: &str,
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        if decision_id == 0
            || mark <= Fixed::ZERO
            || mark_epoch == 0
            || volume <= Fixed::ZERO
            || reason.len() > MAX_DECISION_TEXT
            || evidence.len() > MAX_DECISION_TEXT
        {
            return Err(PerpErrorCode::InvalidOrder);
        }
        if let Some(existing) = self.decisions.get(&decision_id).cloned() {
            if existing.trigger_kind != TriggerKind::Liquidate
                || existing.user != user
                || existing.instrument != instrument
            {
                return Err(PerpErrorCode::DecisionConflict);
            }
            let state = self
                .orders
                .get(&existing.order_id)
                .map_or(OrderState::PendingSubmit, |order| order.state);
            let quote = self
                .instruments
                .get(&instrument)
                .map_or(0, |spec| spec.quote_asset);
            let view = self.account_view(user, quote);
            return Ok(PerpOutcome::Liquidation {
                decision_id,
                order_id: existing.order_id,
                volume: self
                    .orders
                    .get(&existing.order_id)
                    .map_or(volume, |order| order.volume),
                bankruptcy_price: existing.trigger_price,
                state,
                available: view.available,
                held: view.held,
            });
        }
        if mark_epoch < self.mark_epoch {
            return Err(PerpErrorCode::StaleMark);
        }
        let spec = self
            .instruments
            .get(&instrument)
            .cloned()
            .ok_or(PerpErrorCode::UnknownInstrument)?;
        let position = self
            .positions
            .get(&(user, instrument))
            .copied()
            .filter(Position::is_open)
            .ok_or(PerpErrorCode::StalePosition)?;
        if position.updated_seq != position_seq {
            return Err(PerpErrorCode::StalePosition);
        }
        // One active liquidation order per position. A partial fill keeps the
        // order active until the engine terminal event; the next scan then
        // uses the new position sequence.
        if self.active_liquidations.contains_key(&(user, instrument)) {
            return Err(PerpErrorCode::DecisionConflict);
        }
        let risk = self
            .position_risk(user, instrument, mark)
            .ok_or(PerpErrorCode::StalePosition)?;
        let crossed = position.liquidation_price > Fixed::ZERO
            && if position.size.raw() > 0 {
                mark <= position.liquidation_price
            } else {
                mark >= position.liquidation_price
            };
        if risk.health > Fixed::from_units(1) && !crossed {
            return Err(PerpErrorCode::NoLiquidationNeeded);
        }
        if volume > position.size.abs() || volume > spec.max_order {
            return Err(PerpErrorCode::InvalidOrder);
        }
        let bankruptcy_price = self.bankruptcy_price(&position, &spec);
        let order_id = LIQUIDATION_ORDER_BASE | decision_id;
        if self.orders.contains_key(&order_id) {
            return Err(PerpErrorCode::DecisionConflict);
        }
        let side = if position.size.raw() > 0 {
            OrderSide::Sell
        } else {
            OrderSide::Buy
        };
        let engine_side = match side {
            OrderSide::Buy => matchengine_raft::order_book::OrderSide::Buy,
            OrderSide::Sell => matchengine_raft::order_book::OrderSide::Sell,
        };
        // IOC limit at the instrument's mark-relative band edge. It crosses
        // the book like a market order but bounds the worst accepted price and
        // keeps the liquidation inside the same band as ordinary orders.
        let band = Fixed::from_units(10_000);
        let bps = Fixed::from_units(i128::from(spec.price_band_bps.max(1)));
        let price = if side == OrderSide::Sell {
            mark * (band - bps) / band
        } else {
            mark * (band + bps) / band
        };
        let mut engine_order = Order::new(engine_side, price, volume, 0);
        engine_order.live = OrderType::Limit;
        engine_order.tif = TimeInForce::Ioc;
        engine_order.symbol_id = spec.symbol_id;
        engine_order.owner_id = Some(user);
        engine_order.id = order_id as u64;
        engine_order.maker_fee_rate = Fixed::ZERO;
        engine_order.taker_fee_rate = Fixed::ZERO;
        let intent = OrderIntent {
            id: order_id,
            client_key: order_id,
            user,
            instrument,
            side,
            price,
            volume,
            filled_volume: Fixed::ZERO,
            reduce_only: true,
            leverage: 1,
            hold_id: order_id,
            hold_asset: spec.quote_asset,
            hold_amount: Fixed::ZERO,
            state: OrderState::PendingSubmit,
            cancel_pending: false,
            pending_amend: None,
            engine_id: None,
            engine_sequence: None,
            cell: 0,
            decision_id: Some(decision_id),
            engine_order,
            created_seq: seq,
            updated_seq: seq,
        };
        self.orders.insert(order_id, intent);
        self.active_liquidations
            .insert((user, instrument), order_id);
        self.push_outbox(order_id, OutboxKind::Submit, OutboxState::Pending, seq);
        self.push_decision(DecisionRecord {
            decision_id,
            order_id,
            user,
            instrument,
            trigger_kind: TriggerKind::Liquidate,
            trigger_price: bankruptcy_price,
            position_seq,
            mark_epoch,
            mark,
            reason: reason.to_string(),
            evidence: evidence.to_string(),
            created_seq: seq,
        });
        self.mark_epoch = self.mark_epoch.max(mark_epoch);
        let view = self.account_view(user, spec.quote_asset);
        Ok(PerpOutcome::Liquidation {
            decision_id,
            order_id,
            volume,
            bankruptcy_price,
            state: OrderState::PendingSubmit,
            available: view.available,
            held: view.held,
        })
    }

    /// Fund a grouped insurance pool from the external boundary. Idempotent by
    /// `transfer_id`; the reserved namespace keeps it from colliding with a
    /// user collateral transfer.
    fn fund_insurance(
        &mut self,
        transfer_id: TransferId,
        pool: u32,
        asset: AssetId,
        amount: Fixed,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        if amount <= Fixed::ZERO || transfer_id & INSURANCE_REF_NAMESPACE != 0 {
            return Err(PerpErrorCode::InvalidOrder);
        }
        let key = INSURANCE_REF_NAMESPACE | transfer_id;
        let record = crate::types::TransferRecord {
            user: u64::MAX - u64::from(pool),
            asset,
            amount,
            credit: true,
        };
        if let Some(existing) = self.seen_transfers.get(&key) {
            if *existing != record {
                return Err(PerpErrorCode::TransferConflict);
            }
            let balance = self
                .insurance_pools
                .get(&pool)
                .map_or(Fixed::ZERO, |fund| fund.balance);
            return Ok(PerpOutcome::InsuranceFunded { pool, balance });
        }
        if !self.insurance_pools.contains_key(&pool) {
            return Err(PerpErrorCode::UnknownInsurancePool);
        }
        self.external(asset).available -= amount;
        self.accounts
            .entry(AccountKey::insurance(pool, asset))
            .or_default()
            .available += amount;
        let balance = if let Some(fund) = self.insurance_pools.get_mut(&pool) {
            fund.balance += amount;
            fund.balance
        } else {
            Fixed::ZERO
        };
        self.seen_transfers.insert(key, record);
        Ok(PerpOutcome::InsuranceFunded { pool, balance })
    }

    /// Bankruptcy price: the price where isolated equity reaches zero,
    /// including accrued funding. A long is `entry - (margin - accrued)/q`;
    /// a short is `entry + (margin - accrued)/q`.
    fn bankruptcy_price(&self, position: &Position, _spec: &InstrumentSpec) -> Fixed {
        let size = position.size.abs();
        if size <= Fixed::ZERO {
            return Fixed::ZERO;
        }
        let funding_index = self
            .funding
            .get(&position.instrument)
            .map_or(Fixed::ZERO, |funding| funding.index);
        let accrued = position.size * (funding_index - position.funding_index);
        let equity = position.margin - accrued;
        let offset = equity / size;
        let price = if position.size.raw() > 0 {
            position.entry_price - offset
        } else {
            position.entry_price + offset
        };
        price.max(Fixed::ZERO)
    }

    #[allow(clippy::too_many_arguments)]
    /// Absorb a liquidation/funding shortfall from the insurance pool, then
    /// profitable positions ranked by leveraged PnL (ADL), then a pro-rata
    /// socialized loss across open margins. Every debit credits
    /// `target_account`; the returned remainder is unallocated bad debt.
    fn absorb_shortfall(
        &mut self,
        instrument: InstrumentId,
        quote: AssetId,
        mut remaining: Fixed,
        mark: Fixed,
        target_account: AccountKey,
        decision_id: DecisionId,
        order_id: OrderId,
        seq: u64,
    ) -> Fixed {
        if remaining <= Fixed::ZERO {
            return Fixed::ZERO;
        }
        let Some(spec) = self.instruments.get(&instrument).cloned() else {
            return remaining;
        };
        // 1. Insurance pool.
        let pool = spec.insurance_pool;
        let balance = self
            .insurance_pools
            .get(&pool)
            .map_or(Fixed::ZERO, |fund| fund.balance);
        let covered = remaining.min(balance.max(Fixed::ZERO));
        if covered > Fixed::ZERO {
            if let Some(fund) = self.insurance_pools.get_mut(&pool) {
                fund.balance -= covered;
            }
            self.accounts
                .entry(AccountKey::insurance(pool, quote))
                .or_default()
                .available -= covered;
            self.accounts.entry(target_account).or_default().available += covered;
            remaining -= covered;
        }
        if remaining <= Fixed::ZERO {
            return Fixed::ZERO;
        }
        // 2. ADL: profitable positions ranked by leveraged PnL. The MVP books
        // the clawback against isolated margin; order-based ADL stays a TODO.
        let mark = if mark > Fixed::ZERO {
            mark
        } else {
            self.mark_checkpoint
                .get(&instrument)
                .map_or(Fixed::ZERO, |point| point.mark)
        };
        let mut candidates: Vec<(UserId, Fixed)> = self
            .positions
            .iter()
            .filter(|((_, position_instrument), position)| {
                *position_instrument == instrument && position.is_open()
            })
            .filter_map(|((user, _), _)| {
                let risk = self.position_risk(*user, instrument, mark)?;
                (risk.unrealized_pnl > Fixed::ZERO && risk.margin > Fixed::ZERO)
                    .then_some((*user, risk.adl_rank))
            })
            .collect();
        candidates.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
        for (user, _) in candidates {
            if remaining <= Fixed::ZERO {
                break;
            }
            let take = remaining.min(self.position_margin(user, instrument));
            if take <= Fixed::ZERO {
                continue;
            }
            self.debit_margin(user, instrument, quote, take, seq, &spec);
            self.accounts.entry(target_account).or_default().available += take;
            self.push_decision(DecisionRecord {
                decision_id: adl_decision_id(decision_id, user),
                order_id,
                user,
                instrument,
                trigger_kind: TriggerKind::Adl,
                trigger_price: take,
                position_seq: self
                    .positions
                    .get(&(user, instrument))
                    .map_or(0, |position| position.updated_seq),
                mark_epoch: self.mark_epoch,
                mark,
                reason: "adl".to_string(),
                evidence: "insurance_pool_shortfall".to_string(),
                created_seq: seq,
            });
            remaining -= take;
        }
        if remaining <= Fixed::ZERO {
            return Fixed::ZERO;
        }
        // 3. Socialize the residual pro-rata to notional. One deterministic
        // pass; a position pays at most its isolated margin.
        let mut users: Vec<UserId> = self
            .positions
            .iter()
            .filter(|((_, position_instrument), position)| {
                *position_instrument == instrument && position.is_open()
            })
            .map(|((user, _), _)| *user)
            .collect();
        users.sort_unstable();
        let total_notional: Fixed = users.iter().fold(Fixed::ZERO, |sum, user| {
            let size = self
                .positions
                .get(&(*user, instrument))
                .map_or(Fixed::ZERO, |position| position.size.abs());
            sum + size * mark
        });
        if total_notional <= Fixed::ZERO {
            return remaining;
        }
        let pool_remaining = remaining;
        for user in users {
            if remaining <= Fixed::ZERO {
                break;
            }
            let size = self
                .positions
                .get(&(user, instrument))
                .map_or(Fixed::ZERO, |position| position.size.abs());
            let share = pool_remaining * size * mark / total_notional;
            let take = share
                .min(self.position_margin(user, instrument))
                .min(remaining);
            if take <= Fixed::ZERO {
                continue;
            }
            self.debit_margin(user, instrument, quote, take, seq, &spec);
            self.accounts.entry(target_account).or_default().available += take;
            self.push_decision(DecisionRecord {
                decision_id: adl_decision_id(decision_id, user),
                order_id,
                user,
                instrument,
                trigger_kind: TriggerKind::Adl,
                trigger_price: take,
                position_seq: self
                    .positions
                    .get(&(user, instrument))
                    .map_or(0, |position| position.updated_seq),
                mark_epoch: self.mark_epoch,
                mark,
                reason: "socialized_loss".to_string(),
                evidence: "pro_rata_notional".to_string(),
                created_seq: seq,
            });
            remaining -= take;
        }
        remaining
    }

    fn position_margin(&self, user: UserId, instrument: InstrumentId) -> Fixed {
        self.positions
            .get(&(user, instrument))
            .map_or(Fixed::ZERO, |position| position.margin)
    }

    /// Open volume already promised to other reduce-only orders for this
    /// position. Pending conditionals are deliberately excluded: a take-profit
    /// and a stop-loss for the same position may coexist, and each conditional
    /// re-checks the live position when it triggers. Triggered conditionals
    /// have become normal orders and count here, so two triggers cannot both
    /// over-close the same position.
    ///
    /// This is a linear scan over open orders. The number of reduce-only
    /// orders per instrument is small; a per-position index is a later scale
    /// optimization, not a correctness requirement.
    fn reserved_reduce_volume(
        &self,
        user: UserId,
        instrument: InstrumentId,
        side: OrderSide,
        exclude: OrderId,
    ) -> Fixed {
        let mut reserved = Fixed::ZERO;
        for order in self.orders.values() {
            if order.id == exclude
                || order.user != user
                || order.instrument != instrument
                || order.side != side
                || !order.reduce_only
                || order.state.is_terminal()
            {
                continue;
            }
            reserved += order.open_volume();
        }
        reserved
    }

    /// True when `price` is farther than `band_bps` from the mark.
    fn out_of_band(price: Fixed, mark: Fixed, band_bps: u32) -> bool {
        if mark <= Fixed::ZERO || band_bps == 0 {
            return false;
        }
        let deviation = (price - mark).abs().raw().saturating_mul(10_000) / mark.raw();
        deviation > i128::from(band_bps)
    }

    /// Debit isolated margin for ADL/socialized loss, keeping the held claim
    /// and the risk index consistent.
    fn debit_margin(
        &mut self,
        user: UserId,
        instrument: InstrumentId,
        quote: AssetId,
        take: Fixed,
        seq: u64,
        spec: &InstrumentSpec,
    ) {
        if take <= Fixed::ZERO {
            return;
        }
        let Some(position) = self.positions.get(&(user, instrument)).copied() else {
            return;
        };
        let old_liq = position.liquidation_price;
        if old_liq > Fixed::ZERO
            && let Some(index) = self.risk_index.get_mut(&instrument)
        {
            index.remove(old_liq, position.size, user);
        }
        let new_margin = (position.margin - take).max(Fixed::ZERO);
        let margin = position.margin.min(take);
        self.user_held(user, quote).held -= margin;
        let liq = liquidation_price(position.entry_price, position.size, new_margin, spec);
        if let Some(updated) = self.positions.get_mut(&(user, instrument)) {
            updated.margin = new_margin;
            updated.liquidation_price = liq;
            updated.updated_seq = seq;
        }
        if liq > Fixed::ZERO {
            self.risk_index
                .entry(instrument)
                .or_default()
                .insert(liq, position.size, user);
        }
    }

    /// Apply the difference between the liquidation's actual fill PnL and the
    /// bankruptcy-price settlement. A surplus goes to the insurance pool; a
    /// shortfall is absorbed by the pool/ADL/socialized loss.
    #[allow(clippy::too_many_arguments)]
    fn settle_liquidation_delta(
        &mut self,
        instrument: InstrumentId,
        quote: AssetId,
        actual_pnl: Fixed,
        settlement_pnl: Fixed,
        price: Fixed,
        close_volume: Fixed,
        decision_id: DecisionId,
        order_id: OrderId,
        seq: u64,
    ) {
        let Some(spec) = self.instruments.get(&instrument).cloned() else {
            return;
        };
        let fee = price * close_volume * spec.liquidation_fee_rate;
        let delta = actual_pnl - settlement_pnl - fee;
        let pool = spec.insurance_pool;
        if delta > Fixed::ZERO {
            if let Some(fund) = self.insurance_pools.get_mut(&pool) {
                fund.balance += delta;
            }
            self.accounts
                .entry(AccountKey::insurance(pool, quote))
                .or_default()
                .available += delta;
            self.accounts
                .entry(AccountKey::clearing(quote))
                .or_default()
                .available -= delta;
        } else if delta < Fixed::ZERO {
            let _ = self.absorb_shortfall(
                instrument,
                quote,
                -delta,
                price,
                AccountKey::clearing(quote),
                decision_id,
                order_id,
                seq,
            );
        }
    }

    fn set_mark_checkpoint(
        &mut self,
        epoch: u64,
        marks: &[(InstrumentId, MarkPoint)],
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        if epoch <= self.mark_epoch {
            return Err(PerpErrorCode::StaleMark);
        }
        if marks
            .iter()
            .any(|(instrument, _)| !self.instruments.contains_key(instrument))
        {
            return Err(PerpErrorCode::UnknownInstrument);
        }
        for (instrument, mark) in marks {
            self.mark_checkpoint.insert(*instrument, *mark);
        }
        self.mark_epoch = epoch;
        // A coarse checkpoint that moves the mark also sweeps resting
        // risk-increasing orders that are now outside the instrument's price
        // band. Reduce-only orders are never swept: de-risking must remain
        // possible during a fast move. The dispatcher performs the engine
        // cancel and the ingestor confirms it, exactly like an API cancel.
        for (instrument, mark) in marks {
            let Some(spec) = self.instruments.get(instrument).cloned() else {
                continue;
            };
            if mark.mark <= Fixed::ZERO || spec.price_band_bps == 0 {
                continue;
            }
            let swept: Vec<OrderId> = self
                .orders
                .values()
                .filter(|order| {
                    order.instrument == *instrument
                        && !order.reduce_only
                        && !order.state.is_terminal()
                        && order.engine_sequence.is_some()
                        && order.price > Fixed::ZERO
                        && Self::out_of_band(order.price, mark.mark, spec.price_band_bps)
                })
                .map(|order| order.id)
                .collect();
            for order_id in swept {
                let _ = self.cancel_intent(order_id, seq);
            }
        }
        Ok(PerpOutcome::MarkCheckpoint {
            epoch,
            instruments: marks.len() as u32,
        })
    }

    fn release_hold(&mut self, order: &OrderIntent) {
        let Some(hold) = self.holds.remove(&order.hold_id) else {
            return;
        };
        if hold.remaining > Fixed::ZERO {
            self.user_available(order.user, order.hold_asset).available += hold.remaining;
            self.user_held(order.user, order.hold_asset).held -= hold.remaining;
        }
    }

    /// Settle funding against the position's isolated margin. A positive
    /// `accrued` is paid from margin (and the held bucket); a negative value is
    /// credited to margin. The funding account is the zero-sum counterparty.
    /// Returns the position margin after settlement. An unpayable excess is
    /// dropped from margin and remains a funding-account shortfall for the
    /// liquidation/insurance slice (#46f).
    fn settle_funding_margin(
        &mut self,
        user: UserId,
        instrument: InstrumentId,
        funding_index: Fixed,
        accrued: Fixed,
    ) -> Fixed {
        let Some(spec) = self.instruments.get(&instrument).cloned() else {
            return Fixed::ZERO;
        };
        let quote = spec.quote_asset;
        let Some(position) = self.positions.get(&(user, instrument)).copied() else {
            return Fixed::ZERO;
        };
        let old_margin = position.margin;
        let paid = if accrued > Fixed::ZERO {
            accrued.min(old_margin)
        } else {
            Fixed::ZERO
        };
        let receive = if accrued < Fixed::ZERO {
            -accrued
        } else {
            Fixed::ZERO
        };
        if paid > Fixed::ZERO {
            self.user_held(user, quote).held -= paid;
            self.accounts
                .entry(AccountKey::funding(quote))
                .or_default()
                .available += paid;
        }
        if receive > Fixed::ZERO {
            self.user_held(user, quote).held += receive;
            self.accounts
                .entry(AccountKey::funding(quote))
                .or_default()
                .available -= receive;
        }
        let new_margin = (old_margin - paid + receive).max(Fixed::ZERO);
        if let Some(position) = self.positions.get_mut(&(user, instrument)) {
            position.margin = new_margin;
            position.funding_index = funding_index;
        }
        new_margin
    }

    fn settle_pnl(&mut self, user: UserId, asset: AssetId, pnl: Fixed) {
        if pnl == Fixed::ZERO {
            return;
        }
        self.user_available(user, asset).available += pnl;
        self.accounts
            .entry(AccountKey::clearing(asset))
            .or_default()
            .available -= pnl;
    }

    fn push_outbox(&mut self, order_id: OrderId, kind: OutboxKind, state: OutboxState, seq: u64) {
        self.outbox_leases.remove(&(order_id, kind));
        self.outbox_seq = self.outbox_seq.saturating_add(1);
        self.outbox.insert(
            (order_id, kind),
            OutboxRecord {
                order_id,
                kind,
                state,
                attempts: 0,
                seq: self.outbox_seq.max(seq),
            },
        );
    }

    fn mark_outbox(&mut self, order_id: OrderId, kind: OutboxKind, state: OutboxState) {
        if let Some(record) = self.outbox.get_mut(&(order_id, kind)) {
            record.state = state;
        }
        if state != OutboxState::Pending {
            self.outbox_leases.remove(&(order_id, kind));
        }
    }

    fn user_available(&mut self, user: UserId, asset: AssetId) -> &mut Buckets {
        self.accounts
            .entry(AccountKey::user(user, asset, Bucket::Available))
            .or_default()
    }

    fn user_held(&mut self, user: UserId, asset: AssetId) -> &mut Buckets {
        self.accounts
            .entry(AccountKey::user(user, asset, Bucket::Held))
            .or_default()
    }

    fn external(&mut self, asset: AssetId) -> &mut Buckets {
        self.accounts
            .entry(AccountKey::external(asset))
            .or_default()
    }

    pub fn canonical(&self) -> CanonicalState {
        let mut accounts: Vec<_> = self.accounts.iter().map(|(k, v)| (*k, *v)).collect();
        accounts.sort_by_key(|(key, _)| *key);
        let mut holds: Vec<_> = self.holds.iter().map(|(k, v)| (*k, *v)).collect();
        holds.sort_by_key(|(key, _)| *key);
        let mut instruments: Vec<_> = self
            .instruments
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .collect();
        instruments.sort_by_key(|(key, _)| *key);
        let mut positions: Vec<_> = self.positions.iter().map(|(k, v)| (*k, *v)).collect();
        positions.sort_by_key(|(key, _)| *key);
        let mut orders: Vec<_> = self.orders.iter().map(|(k, v)| (*k, *v)).collect();
        orders.sort_by_key(|(key, _)| *key);
        let mut client_keys: Vec<_> = self.client_keys.iter().map(|(k, v)| (*k, *v)).collect();
        client_keys.sort_by_key(|(key, _)| *key);
        let mut sequence_orders: Vec<_> =
            self.sequence_orders.iter().map(|(k, v)| (*k, *v)).collect();
        sequence_orders.sort_by_key(|(key, _)| *key);
        let mut outbox: Vec<_> = self.outbox.iter().map(|(k, v)| (*k, *v)).collect();
        outbox.sort_by_key(|(key, _)| *key);
        let mut seen_transfers: Vec<_> =
            self.seen_transfers.iter().map(|(k, v)| (*k, *v)).collect();
        seen_transfers.sort_by_key(|(key, _)| *key);
        let mut seen_fills: Vec<_> = self.seen_fills.iter().copied().collect();
        seen_fills.sort();
        let mut engine_cursors: Vec<_> =
            self.engine_cursors.iter().map(|(k, v)| (*k, *v)).collect();
        engine_cursors.sort_by_key(|(key, _)| *key);
        let mut mark_checkpoint: Vec<_> =
            self.mark_checkpoint.iter().map(|(k, v)| (*k, *v)).collect();
        mark_checkpoint.sort_by_key(|(key, _)| *key);
        let mut funding: Vec<_> = self.funding.iter().map(|(k, v)| (*k, *v)).collect();
        funding.sort_by_key(|(key, _)| *key);
        let mut funding_sweeps: Vec<_> =
            self.funding_sweeps.iter().map(|(k, v)| (*k, *v)).collect();
        funding_sweeps.sort_by_key(|(key, _)| *key);
        let mut insurance_pools: Vec<_> =
            self.insurance_pools.iter().map(|(k, v)| (*k, *v)).collect();
        insurance_pools.sort_by_key(|(key, _)| *key);
        let mut outbox_leases: Vec<_> = self.outbox_leases.iter().map(|(k, v)| (*k, *v)).collect();
        outbox_leases.sort_by_key(|(key, _)| *key);
        let mut conditionals: Vec<_> = self
            .conditionals
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .collect();
        conditionals.sort_by_key(|(key, _)| *key);
        let mut conditional_client_keys: Vec<_> = self
            .conditional_client_keys
            .iter()
            .map(|(k, v)| (*k, *v))
            .collect();
        conditional_client_keys.sort_by_key(|(key, _)| *key);
        let mut target_status: Vec<_> = self
            .target_status
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .collect();
        target_status.sort_by_key(|(key, _)| *key);
        let decisions: Vec<_> = self
            .decision_queue
            .iter()
            .filter_map(|id| self.decisions.get(id).cloned())
            .collect();
        let bindings: Vec<_> = self.binding_log.iter().copied().collect();
        let mut bridge_transfers: Vec<_> = self
            .bridge_transfers
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .collect();
        bridge_transfers.sort_by_key(|(key, _)| *key);
        let mut bridge_backing: Vec<_> = self
            .bridge_backing
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .collect();
        bridge_backing.sort_by_key(|(key, _)| *key);
        CanonicalState {
            accounts,
            holds,
            instruments,
            positions,
            orders,
            client_keys,
            sequence_orders,
            outbox,
            seen_transfers,
            seen_fills,
            engine_cursors,
            mark_checkpoint,
            funding,
            funding_sweeps,
            insurance_pools,
            mark_epoch: self.mark_epoch,
            outbox_seq: self.outbox_seq,
            seq: self.seq,
            outbox_leases,
            conditionals,
            conditional_client_keys,
            decisions,
            target_status,
            bindings,
            router_seq: self.router_seq,
            bridge_transfers,
            bridge_backing,
        }
    }

    pub fn from_canonical(state: CanonicalState) -> Self {
        let mut decisions = FxHashMap::default();
        let mut decision_queue = VecDeque::new();
        for record in state.decisions {
            decision_queue.push_back(record.decision_id);
            decisions.insert(record.decision_id, record);
        }
        let mut bindings = FxHashMap::default();
        let mut binding_log = VecDeque::new();
        let mut router_seq = state.router_seq;
        for binding in state.bindings {
            router_seq = router_seq.max(binding.seq);
            bindings.insert((binding.target, binding.engine_sequence), binding);
            binding_log.push_back(binding);
        }
        let mut state = Self {
            accounts: state.accounts.into_iter().collect(),
            holds: state.holds.into_iter().collect(),
            instruments: state.instruments.into_iter().collect(),
            positions: state.positions.into_iter().collect(),
            orders: state.orders.into_iter().collect(),
            client_keys: state.client_keys.into_iter().collect(),
            conditionals: state.conditionals.into_iter().collect(),
            conditional_client_keys: state.conditional_client_keys.into_iter().collect(),
            conditional_index: FxHashMap::default(),
            decisions,
            decision_queue,
            sequence_orders: state.sequence_orders.into_iter().collect(),
            bindings,
            binding_log,
            router_seq,
            target_status: state.target_status.into_iter().collect(),
            bridge_transfers: state.bridge_transfers.into_iter().collect(),
            bridge_pending: BTreeSet::new(),
            bridge_backing: state.bridge_backing.into_iter().collect(),
            outbox: state.outbox.into_iter().collect(),
            outbox_leases: state.outbox_leases.into_iter().collect(),
            seen_transfers: state.seen_transfers.into_iter().collect(),
            seen_fills: state.seen_fills.into_iter().collect(),
            engine_cursors: state.engine_cursors.into_iter().collect(),
            mark_checkpoint: state.mark_checkpoint.into_iter().collect(),
            funding: state.funding.into_iter().collect(),
            funding_sweeps: state.funding_sweeps.into_iter().collect(),
            insurance_pools: state.insurance_pools.into_iter().collect(),
            open_interest: FxHashMap::default(),
            position_counts: FxHashMap::default(),
            instrument_positions: FxHashMap::default(),
            risk_index: FxHashMap::default(),
            active_liquidations: FxHashMap::default(),
            mark_epoch: state.mark_epoch,
            outbox_seq: state.outbox_seq,
            seq: state.seq,
        };
        state.rebuild_derived();
        state
    }

    fn rebuild_derived(&mut self) {
        self.bridge_pending.clear();
        for transfer in self.bridge_transfers.values() {
            if transfer.is_pending() {
                self.bridge_pending
                    .insert((transfer.created_ms, transfer.transfer_id));
            }
        }
        self.open_interest.clear();
        self.position_counts.clear();
        self.instrument_positions.clear();
        self.risk_index.clear();
        self.conditional_index.clear();
        self.active_liquidations.clear();
        for order in self.orders.values() {
            if order.state.is_terminal() {
                continue;
            }
            if let Some(decision_id) = order.decision_id
                && self
                    .decisions
                    .get(&decision_id)
                    .is_some_and(|decision| decision.trigger_kind == TriggerKind::Liquidate)
            {
                self.active_liquidations
                    .insert((order.user, order.instrument), order.id);
            }
        }
        for conditional in self.conditionals.values() {
            if conditional.state == ConditionalState::Pending {
                self.conditional_index
                    .entry(conditional.instrument)
                    .or_default()
                    .insert(TriggerKey::new(conditional));
            }
        }
        for ((user, instrument), position) in &self.positions {
            if position.size == Fixed::ZERO {
                continue;
            }
            *self.open_interest.entry(*instrument).or_insert(Fixed::ZERO) += position.size.abs();
            *self.position_counts.entry(*instrument).or_insert(0) += 1;
            self.instrument_positions
                .entry(*instrument)
                .or_default()
                .insert(*user);
            if position.liquidation_price > Fixed::ZERO {
                self.risk_index.entry(*instrument).or_default().insert(
                    position.liquidation_price,
                    position.size,
                    *user,
                );
            }
        }
    }

    pub fn state_hash(&self) -> [u8; 32] {
        let bytes = postcard::to_allocvec(&self.canonical()).expect("canonical state encodes");
        *blake3::hash(&bytes).as_bytes()
    }

    pub fn validate(&self) -> Result<(), String> {
        // Every asset's accounts must sum to zero. The external account is the
        // normal negative offset for collateral credited into the perp ledger.
        let mut asset_totals: BTreeMap<AssetId, Fixed> = BTreeMap::new();
        for (key, buckets) in &self.accounts {
            if buckets.held < Fixed::ZERO {
                return Err(format!("negative held balance for {key:?}"));
            }
            *asset_totals.entry(key.asset).or_insert(Fixed::ZERO) +=
                buckets.available + buckets.held;
        }
        for (asset, total) in asset_totals {
            if total != Fixed::ZERO {
                return Err(format!("asset {asset} does not sum to zero: {total}"));
            }
        }
        for key in self.outbox_leases.keys() {
            if self
                .outbox
                .get(key)
                .is_none_or(|record| record.state != OutboxState::Pending)
            {
                return Err(format!("outbox lease {key:?} is not on a pending record"));
            }
        }
        for (hold_id, hold) in &self.holds {
            if hold.remaining <= Fixed::ZERO {
                return Err(format!("hold {hold_id} has non-positive remainder"));
            }
            if let Some(order_id) = hold.order_id
                && !self.orders.contains_key(&order_id)
                && !self.conditionals.contains_key(&order_id)
            {
                return Err(format!("hold {hold_id} points at missing order {order_id}"));
            }
        }
        // Every held balance must be claimed by exactly one live order hold or
        // position margin. This catches a margin release/take that forgot one
        // side of the user available↔held move.
        let mut claims: BTreeMap<(UserId, AssetId), Fixed> = BTreeMap::new();
        for hold in self.holds.values() {
            *claims.entry((hold.user, hold.asset)).or_insert(Fixed::ZERO) += hold.remaining;
        }
        for ((user, instrument), position) in &self.positions {
            if position.margin < Fixed::ZERO {
                return Err(format!("negative position margin for user {user}"));
            }
            if position.margin == Fixed::ZERO {
                continue;
            }
            let Some(spec) = self.instruments.get(instrument) else {
                return Err(format!("position for missing instrument {instrument}"));
            };
            *claims
                .entry((*user, spec.quote_asset))
                .or_insert(Fixed::ZERO) += position.margin;
        }
        for ((user, asset), claimed) in claims {
            let held = self.held(user, asset);
            if held != claimed {
                return Err(format!(
                    "user {user} asset {asset} holds+margin {claimed} does not match held {held}"
                ));
            }
        }
        for ((target, sequence), order_id) in &self.sequence_orders {
            let Some(order) = self.orders.get(order_id) else {
                return Err(format!(
                    "sequence ({target},{sequence}) points at missing order"
                ));
            };
            if order.engine_sequence != Some(*sequence) {
                return Err(format!(
                    "sequence ({target},{sequence}) disagrees with order"
                ));
            }
        }
        for (order_id, order) in &self.orders {
            if order.filled_volume > order.volume {
                return Err(format!("order {order_id} overfilled"));
            }
            if order.open_volume() > Fixed::ZERO
                && order.state.is_terminal()
                && order.hold_amount > Fixed::ZERO
            {
                // The hold may be released on terminal; not an error.
            }
        }
        for (transfer_id, transfer) in &self.bridge_transfers {
            if transfer.transfer_id != *transfer_id || transfer.amount <= Fixed::ZERO {
                return Err(format!("invalid bridge transfer {transfer_id}"));
            }
            if !bridge_state_reachable(transfer.direction, transfer.state) {
                return Err(format!(
                    "bridge transfer {transfer_id} has unreachable state {:?}",
                    transfer.state
                ));
            }
            let queued = self
                .bridge_pending
                .contains(&(transfer.created_ms, *transfer_id));
            if queued != transfer.is_pending() {
                return Err(format!(
                    "bridge transfer {transfer_id} pending queue mismatch"
                ));
            }
        }
        for (asset, backing) in &self.bridge_backing {
            if backing.asset != *asset
                || backing.spot_escrow < Fixed::ZERO
                || backing.liability < Fixed::ZERO
                || backing.backed != (backing.spot_escrow >= backing.liability)
            {
                return Err(format!("invalid bridge backing for asset {asset}"));
            }
        }
        Ok(())
    }
}

fn bridge_state_reachable(direction: BridgeDirection, state: BridgeState) -> bool {
    if state == BridgeState::Failed {
        return true;
    }
    let mut current = BridgeState::Pending;
    loop {
        if current == state {
            return true;
        }
        let Some(next) = bridge_next(direction, current) else {
            return false;
        };
        current = next;
    }
}

/// Perp ingestion resolves an engine sequence to one order and applies fills
/// by that order's terms, so the submitted engine order must match the intent
/// exactly and must not take a lifecycle the ingestor cannot bind (stop-child,
/// trailing or peg re-insertion). Plain base-quantity limit and market orders
/// are the v1 contract: a market intent carries the reference price used to
/// size the hold, while the engine order has no price. IOC/FOK/GTD/post-only
/// limit flavours stay on the same sequence; stop/trailing/peg/market-to-limit/
/// iceberg lifecycles remain rejected.
fn validate_engine_order(
    order: &matchengine_raft::order_book::Order,
    side: OrderSide,
    price: Fixed,
    volume: Fixed,
    spec: &InstrumentSpec,
) -> Result<(), PerpErrorCode> {
    let side_matches = matches!(
        (order.side, side),
        (matchengine_raft::order_book::OrderSide::Buy, OrderSide::Buy)
            | (
                matchengine_raft::order_book::OrderSide::Sell,
                OrderSide::Sell
            )
    );
    let plain = order.volume_unit == matchengine_raft::order_book::VolumeUnit::Base
        && order.stop_price == Fixed::ZERO
        && order.trail_offset == Fixed::ZERO
        && order.peg.is_none()
        && !order.market_to_limit
        && order.display_volume == Fixed::ZERO
        && order.hidden_volume == Fixed::ZERO;
    // A market order carries only the reference price in the intent; the
    // engine order itself has no price. A limit order must match the intent
    // price exactly because the ledger sizes the hold from those terms.
    let price_matches = match order.live {
        matchengine_raft::order_book::OrderType::Limit => order.price == price,
        matchengine_raft::order_book::OrderType::Market => order.price == Fixed::ZERO,
    };
    if !plain
        || !side_matches
        || !price_matches
        || order.symbol_id != spec.symbol_id
        || order.volume != volume
    {
        return Err(PerpErrorCode::InvalidOrder);
    }
    Ok(())
}

fn liquidation_price(entry: Fixed, size: Fixed, margin: Fixed, spec: &InstrumentSpec) -> Fixed {
    let abs = size.abs();
    if abs <= Fixed::ZERO || entry <= Fixed::ZERO {
        return Fixed::ZERO;
    }
    if margin <= Fixed::ZERO {
        // A fully funding-depleted position is liquidatable at the entry
        // price; keeping it in the index is safer than dropping it.
        return entry;
    }
    let mmr = spec.maintenance_margin_rate(entry * abs);
    if size.raw() > 0 {
        let numerator = entry * abs - margin;
        let denominator = abs * (Fixed::from_units(1) - mmr);
        if numerator <= Fixed::ZERO || denominator <= Fixed::ZERO {
            Fixed::ZERO
        } else {
            numerator / denominator
        }
    } else {
        let numerator = entry * abs + margin;
        let denominator = abs * (Fixed::from_units(1) + mmr);
        if denominator <= Fixed::ZERO {
            Fixed::ZERO
        } else {
            numerator / denominator
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::MarginTier;
    use crate::types::MarkPoint;
    use crate::types::PostingRole;

    fn spec() -> InstrumentSpec {
        InstrumentSpec {
            instrument_id: 1,
            target: 1,
            symbol_id: 1,
            base_asset: 1,
            quote_asset: 2,
            settlement_asset: 2,
            price_tick: Fixed::from_units(1),
            qty_step: Fixed::from_units(1),
            max_leverage: 20,
            margin_tiers: vec![MarginTier {
                max_notional: Fixed::from_units(1_000_000),
                max_leverage: 20,
                maintenance_margin_rate: Fixed::from_units(1) / Fixed::from_units(100),
            }],
            funding_interval_ms: 8 * 60 * 60 * 1000,
            funding_notional: crate::types::FundingNotional::Mark,
            funding_rate_cap: Fixed::from_units(1) / Fixed::from_units(100),
            interest_rate: Fixed::ZERO,
            liquidation_fee_rate: Fixed::ZERO,
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            max_position: Fixed::from_units(1_000),
            max_order: Fixed::from_units(1_000),
            price_band_bps: 500,
            insurance_pool: 1,
            max_mark_age_ms: 5_000,
            max_mark_deviation_bps: 500,
        }
    }

    fn engine_order(
        side: OrderSide,
        price: Fixed,
        volume: Fixed,
    ) -> matchengine_raft::order_book::Order {
        let mut order = matchengine_raft::order_book::Order::new(
            match side {
                OrderSide::Buy => matchengine_raft::order_book::OrderSide::Buy,
                OrderSide::Sell => matchengine_raft::order_book::OrderSide::Sell,
            },
            price,
            volume,
            0,
        );
        order.symbol_id = 1;
        order
    }

    #[allow(clippy::too_many_arguments)]
    fn place(
        order_id: OrderId,
        user: UserId,
        side: OrderSide,
        price: u64,
        volume: u64,
        leverage: u32,
        reduce_only: bool,
        hold_id: HoldId,
        hold_amount: u64,
    ) -> PerpCommand {
        let price = Fixed::from_units(i128::from(price));
        let volume = Fixed::from_units(i128::from(volume));
        PerpCommand::PlacePerpIntent {
            order_id,
            client_key: order_id,
            user,
            instrument: 1,
            side,
            price,
            volume,
            leverage,
            reduce_only,
            hold_id,
            hold_amount: Fixed::from_units(i128::from(hold_amount)),
            engine_order: engine_order(side, price, volume),
        }
    }

    fn bind(order_id: OrderId, engine_sequence: u64) -> PerpCommand {
        PerpCommand::BindPerpOrder {
            order_id,
            engine_id: 1,
            engine_sequence,
            cell: 0,
        }
    }

    fn fill(
        log_index: u64,
        order_sequence: u64,
        counterparty_sequence: u64,
        side: OrderSide,
        price: u64,
        volume: u64,
    ) -> PerpEvent {
        PerpEvent {
            event_id: EventId {
                log_index,
                ordinal: 0,
            },
            kind: PerpEventKind::Fill,
            order_sequence,
            counterparty_sequence: Some(counterparty_sequence),
            previous_sequence: None,
            side,
            price: Fixed::from_units(i128::from(price)),
            volume: Fixed::from_units(i128::from(volume)),
            notional: Fixed::from_units(i128::from(price) * i128::from(volume)),
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
        }
    }

    fn two_user_state() -> PerpState {
        let mut state = PerpState::default();
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec: spec() })
                .is_ok()
        );
        for (index, user) in [7u64, 8u64].into_iter().enumerate() {
            assert!(
                state
                    .apply(&PerpCommand::CreditCollateral {
                        transfer_id: index as u128 + 1,
                        user,
                        asset: 2,
                        amount: Fixed::from_units(1_000),
                    })
                    .is_ok()
            );
        }
        state
    }

    #[allow(clippy::too_many_arguments)]
    fn conditional(
        order_id: OrderId,
        user: UserId,
        side: OrderSide,
        price: u64,
        volume: u64,
        leverage: u32,
        reduce_only: bool,
        trigger_kind: TriggerKind,
        trigger_price: u64,
        trigger_source: TriggerSource,
    ) -> PerpCommand {
        let price = Fixed::from_units(i128::from(price));
        let volume = Fixed::from_units(i128::from(volume));
        PerpCommand::PlacePerpConditional {
            order_id,
            client_key: order_id,
            user,
            instrument: 1,
            side,
            price,
            volume,
            leverage,
            reduce_only,
            trigger_kind,
            trigger_price: Fixed::from_units(i128::from(trigger_price)),
            trigger_source,
            engine_order: engine_order(side, price, volume),
        }
    }

    #[test]
    fn place_rejects_mismatched_or_unsupported_engine_orders() {
        let mut state = two_user_state();

        let mut mismatched = place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10);
        if let PerpCommand::PlacePerpIntent { engine_order, .. } = &mut mismatched {
            engine_order.price = Fixed::from_units(101);
        }
        assert!(matches!(
            state.apply(&mismatched).outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::InvalidOrder
            }
        ));

        let mut stop = place(11, 7, OrderSide::Buy, 100, 1, 10, false, 13, 10);
        if let PerpCommand::PlacePerpIntent { engine_order, .. } = &mut stop {
            engine_order.stop_price = Fixed::from_units(99);
        }
        assert!(matches!(
            state.apply(&stop).outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::InvalidOrder
            }
        ));

        let mut quote = place(12, 7, OrderSide::Buy, 100, 1, 10, false, 14, 10);
        if let PerpCommand::PlacePerpIntent { engine_order, .. } = &mut quote {
            engine_order.volume_unit = matchengine_raft::order_book::VolumeUnit::Quote;
        }
        assert!(matches!(
            state.apply(&quote).outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::InvalidOrder
            }
        ));
    }

    #[test]
    fn market_intents_use_a_reference_price_but_the_engine_order_has_none() {
        let mut state = two_user_state();
        let mut order = engine_order(OrderSide::Buy, Fixed::from_units(100), Fixed::from_units(1));
        order.live = matchengine_raft::order_book::OrderType::Market;
        order.price = Fixed::ZERO;
        let market = PerpCommand::PlacePerpIntent {
            order_id: 30,
            client_key: 30,
            user: 7,
            instrument: 1,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            leverage: 10,
            reduce_only: false,
            hold_id: 30,
            hold_amount: Fixed::from_units(10),
            engine_order: order,
        };
        assert!(matches!(
            state.apply(&market).outcome,
            PerpOutcome::Intent {
                order_id: 30,
                state: OrderState::PendingSubmit,
                ..
            }
        ));

        let mut priced_market = order;
        priced_market.price = Fixed::from_units(100);
        let rejected = PerpCommand::PlacePerpIntent {
            order_id: 31,
            client_key: 31,
            user: 7,
            instrument: 1,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            leverage: 10,
            reduce_only: false,
            hold_id: 31,
            hold_amount: Fixed::from_units(10),
            engine_order: priced_market,
        };
        assert!(matches!(
            state.apply(&rejected).outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::InvalidOrder
            }
        ));
    }

    #[test]
    fn close_only_blocks_risk_increasing_amends_but_allows_reductions() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&place(10, 7, OrderSide::Buy, 100, 2, 10, false, 12, 20))
                .is_ok()
        );
        assert!(state.apply(&bind(10, 1)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::SetTargetStatus {
                    target: 1,
                    close_only: true,
                    reason: "test close-only".to_string(),
                })
                .is_ok()
        );

        let increased = state.apply(&PerpCommand::AmendPerpIntent {
            order_id: 10,
            new_price: Fixed::from_units(101),
            new_volume: Fixed::from_units(3),
            new_hold_amount: Fixed::from_units(31),
        });
        assert!(matches!(
            increased.outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::TargetClosed
            }
        ));

        let reduced = state.apply(&PerpCommand::AmendPerpIntent {
            order_id: 10,
            new_price: Fixed::from_units(99),
            new_volume: Fixed::from_units(1),
            new_hold_amount: Fixed::from_units(10),
        });
        assert!(matches!(reduced.outcome, PerpOutcome::Applied { .. }));
        assert_eq!(
            state.order(10).unwrap().pending_amend.unwrap().new_volume,
            Fixed::from_units(1)
        );
    }

    #[test]
    fn bridge_transfers_follow_direction_states_and_gate_new_risk() {
        let mut state = two_user_state();
        let begin = PerpCommand::BeginBridgeTransfer {
            transfer_id: 1,
            user: 7,
            asset: 2,
            amount: Fixed::from_units(100),
            direction: BridgeDirection::Deposit,
            now_ms: 1_000,
        };
        assert!(matches!(
            state.apply(&begin).outcome,
            PerpOutcome::BridgeTransfer {
                state: BridgeState::Pending,
                ..
            }
        ));
        assert!(matches!(
            state.apply(&begin).outcome,
            PerpOutcome::BridgeTransfer {
                state: BridgeState::Pending,
                ..
            }
        ));
        let invalid = PerpCommand::BeginBridgeTransfer {
            transfer_id: crate::types::BRIDGE_REF_NAMESPACE,
            user: 7,
            asset: 2,
            amount: Fixed::from_units(1),
            direction: BridgeDirection::Deposit,
            now_ms: 1_500,
        };
        assert!(matches!(
            state.apply(&invalid).outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::InvalidOrder
            }
        ));
        let conflict = PerpCommand::BeginBridgeTransfer {
            transfer_id: 1,
            user: 7,
            asset: 2,
            amount: Fixed::from_units(1),
            direction: BridgeDirection::Deposit,
            now_ms: 2_000,
        };
        assert!(matches!(
            state.apply(&conflict).outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::TransferConflict
            }
        ));

        let deposit = |to| PerpCommand::AdvanceBridgeTransfer {
            transfer_id: 1,
            to,
            now_ms: 1_100,
        };
        // Skipping the source leg is rejected.
        assert!(matches!(
            state
                .apply(&deposit(BridgeState::SpotDestinationApplied))
                .outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::InvalidBridgeTransition
            }
        ));
        assert!(
            state
                .apply(&deposit(BridgeState::SpotSourceApplied))
                .is_ok()
        );
        assert!(
            state
                .apply(&deposit(BridgeState::SpotDestinationApplied))
                .is_ok()
        );
        assert!(state.apply(&deposit(BridgeState::Complete)).is_ok());
        assert_eq!(state.bridge_stats().complete, 1);
        assert_eq!(state.bridge_stats().pending, 0);

        // A withdrawal starts with the perp leg.
        assert!(
            state
                .apply(&PerpCommand::BeginBridgeTransfer {
                    transfer_id: 2,
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(40),
                    direction: BridgeDirection::Withdraw,
                    now_ms: 2_000,
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::AdvanceBridgeTransfer {
                    transfer_id: 2,
                    to: BridgeState::PerpApplied,
                    now_ms: 2_100,
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::FailBridgeTransfer {
                    transfer_id: 2,
                    reason: "test".to_string(),
                    now_ms: 2_200,
                })
                .is_ok()
        );
        assert_eq!(state.bridge_stats().failed, 1);

        // The gate blocks a new non-reduce-only placement when the escrow does
        // not cover perp liabilities, and clears when reconciliation says it is
        // backed.
        assert_eq!(state.bridge_liability(2), Fixed::from_units(2_000));
        assert!(
            state
                .apply(&PerpCommand::SetBridgeBacking {
                    asset: 2,
                    spot_escrow: Fixed::from_units(1_000),
                    liability: Fixed::from_units(2_000),
                    reason: "under".to_string(),
                    now_ms: 3_000,
                })
                .is_ok()
        );
        assert!(matches!(
            state
                .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10))
                .outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::BridgeNotBacked
            }
        ));
        assert!(
            state
                .apply(&PerpCommand::SetBridgeBacking {
                    asset: 2,
                    spot_escrow: Fixed::from_units(2_000),
                    liability: Fixed::from_units(2_000),
                    reason: "backed".to_string(),
                    now_ms: 3_100,
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10))
                .is_ok()
        );
    }

    #[test]
    fn close_only_keeps_idempotent_retries_and_allows_reduce_only_conditionals() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10))
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::SetTargetStatus {
                    target: 1,
                    close_only: true,
                    reason: "test close-only".to_string(),
                })
                .is_ok()
        );

        // A retry of the already-accepted placement resolves to the existing
        // intent instead of failing the close-only gate.
        let retry = state.apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10));
        assert!(matches!(
            retry.outcome,
            PerpOutcome::Intent { order_id: 10, .. }
        ));

        // A genuinely new non-reduce-only placement is still gated.
        let rejected = state.apply(&place(11, 7, OrderSide::Buy, 99, 1, 10, false, 13, 10));
        assert!(matches!(
            rejected.outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::TargetClosed
            }
        ));

        // A protective reduce-only conditional adds no risk and is allowed.
        let protective = state.apply(&conditional(
            20,
            7,
            OrderSide::Sell,
            110,
            1,
            10,
            true,
            TriggerKind::TakeProfit,
            111,
            TriggerSource::Mark,
        ));
        assert!(matches!(
            protective.outcome,
            PerpOutcome::Conditional { order_id: 20, .. }
        ));

        // An entry conditional still adds risk and stays gated.
        let entry = state.apply(&conditional(
            21,
            7,
            OrderSide::Buy,
            100,
            1,
            10,
            false,
            TriggerKind::StopLoss,
            90,
            TriggerSource::Mark,
        ));
        assert!(matches!(
            entry.outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::TargetClosed
            }
        ));
    }

    #[test]
    fn cross_cell_postings_apply_one_side_and_skip_duplicates() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(10, 1)).is_ok());
        let event_id = EventId {
            log_index: 9,
            ordinal: 1,
        };
        let posting = PerpPosting {
            event_id,
            kind: PerpEventKind::Fill,
            order_sequence: 1,
            counterparty_sequence: None,
            previous_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::from_units(100),
            fee: Fixed::ZERO,
            role: PostingRole::Taker,
        };
        let response = state.apply(&PerpCommand::ApplyPerpPostings {
            target: 1,
            engine_id: 1,
            cursor: event_id,
            postings: vec![posting],
        });
        assert!(matches!(
            response.outcome,
            PerpOutcome::PostingsIngested { applied: 1, .. }
        ));
        assert_eq!(
            state.order_view(10).unwrap().order.filled_volume,
            Fixed::from_units(1)
        );
        assert_eq!(
            state.position_view(7, 1).unwrap().position.size,
            Fixed::from_units(1)
        );

        let response = state.apply(&PerpCommand::ApplyPerpPostings {
            target: 1,
            engine_id: 1,
            cursor: event_id,
            postings: vec![posting],
        });
        assert!(matches!(
            response.outcome,
            PerpOutcome::PostingsIngested { skipped: 1, .. }
        ));
        assert_eq!(
            state.order_view(10).unwrap().order.filled_volume,
            Fixed::from_units(1)
        );
        assert!(state.posting_applied(1, 9, 1));
        state.validate().unwrap();
    }

    #[test]
    fn maker_posting_uses_the_opposite_side() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&place(20, 8, OrderSide::Sell, 100, 1, 10, false, 22, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(20, 2)).is_ok());
        let posting = PerpPosting {
            event_id: EventId {
                log_index: 10,
                ordinal: 0,
            },
            kind: PerpEventKind::Fill,
            order_sequence: 2,
            counterparty_sequence: Some(1),
            previous_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::from_units(100),
            fee: Fixed::ZERO,
            role: PostingRole::Maker,
        };
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpPostings {
                    target: 1,
                    engine_id: 1,
                    cursor: EventId {
                        log_index: 10,
                        ordinal: 0
                    },
                    postings: vec![posting],
                })
                .is_ok()
        );
        assert_eq!(
            state.position_view(8, 1).unwrap().position.size,
            Fixed::from_units(-1)
        );
        state.validate().unwrap();
    }

    #[test]
    fn conditional_trigger_logs_a_decision_and_reuses_the_hold() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&conditional(
                    100,
                    7,
                    OrderSide::Sell,
                    100,
                    1,
                    10,
                    false,
                    TriggerKind::TakeProfit,
                    110,
                    TriggerSource::Mark,
                ))
                .is_ok()
        );
        assert_eq!(state.available(7, 2), Fixed::from_units(990));
        assert_eq!(state.held(7, 2), Fixed::from_units(10));
        assert_eq!(state.stats().conditional_orders, 1);
        assert!(
            state
                .triggerable(1, Fixed::from_units(109), None, 10)
                .is_empty()
        );
        assert_eq!(
            state.triggerable(1, Fixed::from_units(110), None, 10).len(),
            1
        );

        let response = state.apply(&PerpCommand::TriggerPerpConditional {
            decision_id: 500,
            order_id: 100,
            trigger_kind: TriggerKind::TakeProfit,
            position_seq: 0,
            mark_epoch: 1,
            mark: Fixed::from_units(111),
            reason: "mark crossed take-profit".to_string(),
            evidence: "oracle-a=111".to_string(),
        });
        assert!(matches!(response.outcome, PerpOutcome::Triggered { .. }));
        assert_eq!(state.stats().decisions, 1);
        assert_eq!(state.available(7, 2), Fixed::from_units(990));
        assert_eq!(state.held(7, 2), Fixed::from_units(10));
        let order = state.order_view(100).expect("triggered order");
        assert_eq!(order.order.state, OrderState::PendingSubmit);
        assert_eq!(order.order.decision_id, Some(500));
        let decision = state.decision(500).expect("decision");
        assert_eq!(decision.mark, Fixed::from_units(111));
        assert_eq!(decision.position_seq, 0);
        assert!(
            state
                .pending_outbox(10)
                .iter()
                .any(|record| record.order_id == 100 && record.kind == OutboxKind::Submit)
        );

        // The same decision retried is idempotent; a different one conflicts.
        assert!(
            state
                .apply(&PerpCommand::TriggerPerpConditional {
                    decision_id: 500,
                    order_id: 100,
                    trigger_kind: TriggerKind::TakeProfit,
                    position_seq: 0,
                    mark_epoch: 1,
                    mark: Fixed::from_units(111),
                    reason: "retry".to_string(),
                    evidence: "retry".to_string(),
                })
                .is_ok()
        );
        assert!(matches!(
            state
                .apply(&PerpCommand::TriggerPerpConditional {
                    decision_id: 501,
                    order_id: 100,
                    trigger_kind: TriggerKind::TakeProfit,
                    position_seq: 0,
                    mark_epoch: 1,
                    mark: Fixed::from_units(111),
                    reason: "duplicate".to_string(),
                    evidence: "duplicate".to_string(),
                })
                .outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::DecisionConflict
            }
        ));
        state.validate().unwrap();
    }

    #[test]
    fn conditional_cancel_releases_the_hold_and_stale_marks_are_rejected() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&conditional(
                    200,
                    7,
                    OrderSide::Buy,
                    100,
                    1,
                    10,
                    false,
                    TriggerKind::TakeProfit,
                    90,
                    TriggerSource::Mark,
                ))
                .is_ok()
        );
        assert_eq!(state.held(7, 2), Fixed::from_units(10));
        assert!(
            state
                .apply(&PerpCommand::CancelPerpConditional { order_id: 200 })
                .is_ok()
        );
        assert_eq!(state.held(7, 2), Fixed::ZERO);
        assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
        assert_eq!(
            state.conditional(200).unwrap().state,
            ConditionalState::Cancelled
        );
        assert!(
            state
                .triggerable(1, Fixed::from_units(80), None, 10)
                .is_empty()
        );

        assert!(
            state
                .apply(&PerpCommand::SetMarkCheckpoint {
                    epoch: 5,
                    marks: vec![(
                        1,
                        MarkPoint {
                            index: Fixed::from_units(100),
                            mark: Fixed::from_units(100),
                            timestamp_ms: 1,
                        },
                    )],
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&conditional(
                    210,
                    7,
                    OrderSide::Sell,
                    100,
                    1,
                    10,
                    false,
                    TriggerKind::TakeProfit,
                    110,
                    TriggerSource::Mark,
                ))
                .is_ok()
        );
        assert!(matches!(
            state
                .apply(&PerpCommand::TriggerPerpConditional {
                    decision_id: 600,
                    order_id: 210,
                    trigger_kind: TriggerKind::TakeProfit,
                    position_seq: 0,
                    mark_epoch: 4,
                    mark: Fixed::from_units(111),
                    reason: "stale".to_string(),
                    evidence: "stale".to_string(),
                })
                .outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::StaleMark
            }
        ));
        assert!(matches!(
            state
                .apply(&PerpCommand::TriggerPerpConditional {
                    decision_id: 601,
                    order_id: 210,
                    trigger_kind: TriggerKind::TakeProfit,
                    position_seq: 0,
                    mark_epoch: 5,
                    mark: Fixed::from_units(100),
                    reason: "not crossed".to_string(),
                    evidence: "not crossed".to_string(),
                })
                .outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::TriggerNotCrossed
            }
        ));
        assert!(matches!(
            state
                .apply(&conditional(
                    220,
                    7,
                    OrderSide::Sell,
                    100,
                    1,
                    10,
                    false,
                    TriggerKind::StopLoss,
                    90,
                    TriggerSource::Last,
                ))
                .outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::TriggerSourceUnsupported
            }
        ));
        assert!(
            state
                .apply(&PerpCommand::TriggerPerpConditional {
                    decision_id: 602,
                    order_id: 210,
                    trigger_kind: TriggerKind::TakeProfit,
                    position_seq: 0,
                    mark_epoch: 5,
                    mark: Fixed::from_units(111),
                    reason: "mark crossed".to_string(),
                    evidence: "oracle-a=111".to_string(),
                })
                .is_ok()
        );
        assert_eq!(state.decision(602).unwrap().mark_epoch, 5);
        state.validate().unwrap();
    }

    #[test]
    fn reduce_only_trigger_requires_the_current_position_sequence() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(20, 8, OrderSide::Sell, 100, 1, 10, false, 22, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(10, 1)).is_ok());
        assert!(state.apply(&bind(20, 2)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(1, 1, 2, OrderSide::Buy, 100, 1)],
                })
                .is_ok()
        );
        let position_seq = state.position_view(7, 1).unwrap().position.updated_seq;
        assert!(
            state
                .apply(&conditional(
                    300,
                    7,
                    OrderSide::Sell,
                    100,
                    1,
                    10,
                    true,
                    TriggerKind::StopLoss,
                    90,
                    TriggerSource::Mark,
                ))
                .is_ok()
        );
        assert_eq!(state.held(7, 2), Fixed::from_units(10));
        assert!(matches!(
            state
                .apply(&PerpCommand::TriggerPerpConditional {
                    decision_id: 700,
                    order_id: 300,
                    trigger_kind: TriggerKind::StopLoss,
                    position_seq: position_seq + 1,
                    mark_epoch: 1,
                    mark: Fixed::from_units(89),
                    reason: "stale position".to_string(),
                    evidence: "test".to_string(),
                })
                .outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::StalePosition
            }
        ));
        assert!(
            state
                .apply(&PerpCommand::TriggerPerpConditional {
                    decision_id: 701,
                    order_id: 300,
                    trigger_kind: TriggerKind::StopLoss,
                    position_seq,
                    mark_epoch: 1,
                    mark: Fixed::from_units(89),
                    reason: "stop-loss".to_string(),
                    evidence: "oracle-a=89".to_string(),
                })
                .is_ok()
        );
        let order = state.order_view(300).expect("reduce-only order");
        assert!(order.order.reduce_only);
        state.validate().unwrap();
    }

    #[test]
    fn reduce_only_fill_cannot_flip_the_position() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(20, 8, OrderSide::Sell, 100, 1, 10, false, 22, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(10, 1)).is_ok());
        assert!(state.apply(&bind(20, 2)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(1, 1, 2, OrderSide::Buy, 100, 1)],
                })
                .is_ok()
        );
        // A full-size reduce-only order rests, then a normal sell flips the
        // position before the reduce-only fill. The ledger must reject the
        // stale reduce-only fill instead of opening unintended exposure.
        assert!(
            state
                .apply(&place(30, 7, OrderSide::Sell, 100, 1, 10, true, 30, 1))
                .is_ok()
        );
        assert!(state.apply(&bind(30, 3)).is_ok());
        assert!(
            state
                .apply(&place(31, 7, OrderSide::Sell, 100, 2, 10, false, 31, 20))
                .is_ok()
        );
        assert!(state.apply(&bind(31, 4)).is_ok());
        assert!(
            state
                .apply(&place(33, 8, OrderSide::Buy, 100, 2, 10, false, 33, 20))
                .is_ok()
        );
        assert!(state.apply(&bind(33, 5)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(2, 4, 5, OrderSide::Sell, 100, 2)],
                })
                .is_ok()
        );
        assert!(state.position_view(7, 1).unwrap().position.size < Fixed::ZERO);
        assert!(matches!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(3, 3, 5, OrderSide::Sell, 100, 1)],
                })
                .outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::InvalidOrder
            }
        ));
    }

    #[test]
    fn mark_checkpoint_sweeps_out_of_band_risk_but_not_reduce_only_orders() {
        let mut state = two_user_state();
        let checkpoint = |epoch: u64, mark: u64| PerpCommand::SetMarkCheckpoint {
            epoch,
            marks: vec![(
                1,
                MarkPoint {
                    index: Fixed::from_units(i128::from(mark)),
                    mark: Fixed::from_units(i128::from(mark)),
                    timestamp_ms: 1,
                },
            )],
        };
        assert!(state.apply(&checkpoint(1, 100)).is_ok());
        // Open a one-unit long.
        assert!(
            state
                .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(20, 8, OrderSide::Sell, 100, 1, 10, false, 22, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(10, 1)).is_ok());
        assert!(state.apply(&bind(20, 2)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(1, 1, 2, OrderSide::Buy, 100, 1)],
                })
                .is_ok()
        );
        // One new-risk buy and one reduce-only sell, both at 100.
        assert!(
            state
                .apply(&place(30, 7, OrderSide::Buy, 100, 1, 10, false, 30, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(30, 3)).is_ok());
        assert!(
            state
                .apply(&place(31, 7, OrderSide::Sell, 100, 1, 10, true, 31, 1))
                .is_ok()
        );
        assert!(state.apply(&bind(31, 4)).is_ok());
        // A 20% mark move (100 -> 80) is beyond the 5% band.
        assert!(state.apply(&checkpoint(2, 80)).is_ok());
        assert!(state.order_view(30).unwrap().order.cancel_pending);
        assert!(
            state
                .outbox
                .get(&(30, OutboxKind::Cancel))
                .is_some_and(|record| record.state == OutboxState::Pending)
        );
        assert!(!state.order_view(31).unwrap().order.cancel_pending);
        assert!(!state.outbox.contains_key(&(31, OutboxKind::Cancel)));
    }

    #[test]
    fn conditionals_are_listed_per_user_newest_first() {
        let mut state = two_user_state();
        for (id, user) in [(100, 7), (101, 7), (102, 8)] {
            assert!(
                state
                    .apply(&conditional(
                        id,
                        user,
                        OrderSide::Buy,
                        100,
                        1,
                        10,
                        false,
                        TriggerKind::StopLoss,
                        101,
                        TriggerSource::Mark,
                    ))
                    .is_ok()
            );
        }
        let rows = state.conditionals(7, 16);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, 101);
        assert_eq!(rows[1].id, 100);
        assert!(rows.iter().all(|row| row.user == 7));
        assert_eq!(state.conditionals(7, 1).len(), 1);
        assert_eq!(state.conditionals(8, 16)[0].id, 102);
        state.validate().unwrap();
    }

    #[test]
    fn reduce_only_reservations_block_concurrent_over_close() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&place(10, 7, OrderSide::Buy, 100, 2, 10, false, 12, 20))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(20, 8, OrderSide::Sell, 100, 2, 10, false, 22, 20))
                .is_ok()
        );
        assert!(state.apply(&bind(10, 1)).is_ok());
        assert!(state.apply(&bind(20, 2)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(1, 1, 2, OrderSide::Buy, 100, 2)],
                })
                .is_ok()
        );
        // Two one-unit reduce-only orders fit the two-unit long.
        assert!(
            state
                .apply(&place(30, 7, OrderSide::Sell, 100, 1, 10, true, 30, 1))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(31, 7, OrderSide::Sell, 100, 1, 10, true, 31, 1))
                .is_ok()
        );
        // A third would over-close and is rejected while the first two rest.
        assert!(matches!(
            state
                .apply(&place(32, 7, OrderSide::Sell, 100, 1, 10, true, 32, 1))
                .outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::InvalidOrder
            }
        ));
        // TP and SL conditionals may coexist before either fires.
        assert!(
            state
                .apply(&conditional(
                    40,
                    7,
                    OrderSide::Sell,
                    100,
                    1,
                    10,
                    true,
                    TriggerKind::StopLoss,
                    90,
                    TriggerSource::Mark,
                ))
                .is_ok()
        );
        assert!(
            state
                .apply(&conditional(
                    41,
                    7,
                    OrderSide::Sell,
                    100,
                    1,
                    10,
                    true,
                    TriggerKind::TakeProfit,
                    110,
                    TriggerSource::Mark,
                ))
                .is_ok()
        );
        // The two resting orders already reserve the whole position, so the
        // stop cannot also trigger.
        let position_seq = state.position_view(7, 1).unwrap().position.updated_seq;
        assert!(matches!(
            state
                .apply(&PerpCommand::TriggerPerpConditional {
                    decision_id: 700,
                    order_id: 40,
                    trigger_kind: TriggerKind::StopLoss,
                    position_seq,
                    mark_epoch: 1,
                    mark: Fixed::from_units(89),
                    reason: "stop".to_string(),
                    evidence: "test".to_string(),
                })
                .outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::StalePosition
            }
        ));
        state.validate().unwrap();
    }

    fn position(user: UserId, size: i128, entry: i128, margin: i128, liq: i128) -> Position {
        Position {
            user,
            instrument: 1,
            size: Fixed::from_units(size),
            entry_price: Fixed::from_units(entry),
            margin: Fixed::from_units(margin),
            realized_pnl: Fixed::ZERO,
            funding_index: Fixed::ZERO,
            liquidation_price: Fixed::from_units(liq),
            state: PositionState::Open,
            opened_seq: 1,
            updated_seq: 1,
        }
    }

    fn canonical(
        positions: Vec<Position>,
        mut accounts: Vec<(AccountKey, Buckets)>,
    ) -> CanonicalState {
        let mut external_margin = Fixed::ZERO;
        for position in &positions {
            if position.margin <= Fixed::ZERO {
                continue;
            }
            accounts.push((
                AccountKey::user(position.user, 2, Bucket::Held),
                Buckets {
                    available: Fixed::ZERO,
                    held: position.margin,
                },
            ));
            external_margin += position.margin;
        }
        if external_margin > Fixed::ZERO {
            let external = AccountKey::external(2);
            if let Some((_, buckets)) = accounts.iter_mut().find(|(key, _)| *key == external) {
                buckets.available -= external_margin;
            } else {
                accounts.push((
                    external,
                    Buckets {
                        available: -external_margin,
                        held: Fixed::ZERO,
                    },
                ));
            }
        }
        CanonicalState {
            accounts,
            holds: Vec::new(),
            instruments: vec![(1, spec())],
            positions: positions
                .into_iter()
                .map(|position| ((position.user, 1), position))
                .collect(),
            orders: Vec::new(),
            client_keys: Vec::new(),
            sequence_orders: Vec::new(),
            outbox: Vec::new(),
            seen_transfers: Vec::new(),
            seen_fills: Vec::new(),
            engine_cursors: Vec::new(),
            mark_checkpoint: Vec::new(),
            funding: vec![(
                1,
                FundingState::new(spec().funding_interval_ms, spec().funding_rate_cap),
            )],
            funding_sweeps: Vec::new(),
            insurance_pools: vec![(
                1,
                InsuranceFund {
                    pool: 1,
                    balance: Fixed::ZERO,
                },
            )],
            mark_epoch: 0,
            outbox_seq: 0,
            seq: 0,
            outbox_leases: Vec::new(),
            conditionals: Vec::new(),
            conditional_client_keys: Vec::new(),
            decisions: Vec::new(),
            target_status: Vec::new(),
            bindings: Vec::new(),
            router_seq: 0,
            bridge_transfers: Vec::new(),
            bridge_backing: Vec::new(),
        }
    }

    fn credit_accounts(users: &[UserId], amount: i128) -> Vec<(AccountKey, Buckets)> {
        let mut accounts = Vec::new();
        for user in users {
            accounts.push((
                AccountKey::user(*user, 2, Bucket::Available),
                Buckets {
                    available: Fixed::from_units(amount),
                    held: Fixed::ZERO,
                },
            ));
        }
        accounts.push((
            AccountKey::external(2),
            Buckets {
                available: Fixed::from_units(-amount * users.len() as i128),
                held: Fixed::ZERO,
            },
        ));
        accounts
    }

    #[test]
    fn collateral_transfers_are_idempotent_and_conflict_aware() {
        let mut state = PerpState::default();
        let credit = PerpCommand::CreditCollateral {
            transfer_id: 1,
            user: 7,
            asset: 2,
            amount: Fixed::from_units(1_000),
        };
        assert!(state.apply(&credit).is_ok());
        assert!(state.apply(&credit).is_ok());
        assert_eq!(state.available(7, 2), Fixed::from_units(1_000));

        let conflict = PerpCommand::CreditCollateral {
            transfer_id: 1,
            user: 7,
            asset: 2,
            amount: Fixed::from_units(1),
        };
        assert!(matches!(
            state.apply(&conflict).outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::TransferConflict
            }
        ));

        let debit = PerpCommand::DebitCollateral {
            transfer_id: 2,
            user: 7,
            asset: 2,
            amount: Fixed::from_units(100),
        };
        assert!(state.apply(&debit).is_ok());
        assert!(state.apply(&debit).is_ok());
        assert_eq!(state.available(7, 2), Fixed::from_units(900));
        state.validate().unwrap();
    }

    #[test]
    fn batch_applies_each_command_with_its_own_response() {
        let mut state = PerpState::default();
        let response = state.apply(&PerpCommand::Batch {
            commands: vec![
                PerpCommand::CreditCollateral {
                    transfer_id: 1,
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(100),
                },
                PerpCommand::CreditCollateral {
                    transfer_id: 2,
                    user: 8,
                    asset: 2,
                    amount: Fixed::from_units(200),
                },
            ],
        });
        assert_eq!(response.batch.len(), 2);
        assert!(response.batch.iter().all(PerpResponse::is_ok));
        assert_eq!(state.available(7, 2), Fixed::from_units(100));
        assert_eq!(state.available(8, 2), Fixed::from_units(200));
        state.validate().unwrap();
    }

    #[test]
    fn intent_hold_is_reserved_and_released_on_reject() {
        let mut state = PerpState::default();
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec: spec() })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::CreditCollateral {
                    transfer_id: 1,
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(1_000),
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::PlacePerpIntent {
                    order_id: 10,
                    client_key: 11,
                    user: 7,
                    instrument: 1,
                    side: OrderSide::Buy,
                    price: Fixed::from_units(100),
                    volume: Fixed::from_units(1),
                    leverage: 10,
                    reduce_only: false,
                    hold_id: 12,
                    hold_amount: Fixed::from_units(10),
                    engine_order: engine_order(
                        OrderSide::Buy,
                        Fixed::from_units(100),
                        Fixed::from_units(1),
                    ),
                })
                .is_ok()
        );
        assert_eq!(state.available(7, 2), Fixed::from_units(990));
        assert_eq!(state.held(7, 2), Fixed::from_units(10));
        assert!(
            state
                .apply(&PerpCommand::RejectPerpOrder { order_id: 10 })
                .is_ok()
        );
        assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
        assert_eq!(state.held(7, 2), Fixed::ZERO);
        state.validate().unwrap();
    }

    fn amended_event(
        log_index: u64,
        previous_sequence: u64,
        order_sequence: u64,
        price: i64,
        volume: i64,
    ) -> PerpEvent {
        PerpEvent {
            event_id: EventId {
                log_index,
                ordinal: 0,
            },
            kind: PerpEventKind::Amended,
            order_sequence,
            counterparty_sequence: None,
            previous_sequence: Some(previous_sequence),
            side: OrderSide::Buy,
            price: Fixed::from_units(i128::from(price)),
            volume: Fixed::from_units(i128::from(volume)),
            notional: Fixed::ZERO,
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
        }
    }

    #[test]
    fn amend_reserves_delta_and_confirms_new_terms() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&place(100, 7, OrderSide::Buy, 100, 2, 10, false, 101, 20))
                .is_ok()
        );
        assert!(state.apply(&bind(100, 1)).is_ok());

        assert!(
            state
                .apply(&PerpCommand::AmendPerpIntent {
                    order_id: 100,
                    new_price: Fixed::from_units(101),
                    new_volume: Fixed::from_units(2),
                    new_hold_amount: Fixed::from_units(21),
                })
                .is_ok()
        );
        let pending = state.order(100).unwrap();
        assert!(pending.pending_amend.is_some());
        assert_eq!(pending.state, OrderState::Open);
        assert_eq!(state.available(7, 2), Fixed::from_units(979));
        assert_eq!(state.held(7, 2), Fixed::from_units(21));
        assert_eq!(
            state.order_view(100).unwrap().amend,
            Some(OutboxState::Pending)
        );
        // The dispatcher closes the engine-write outbox record but leaves the
        // terms pending for the ingestor's replicated Amended event.
        assert!(
            state
                .apply(&PerpCommand::AckAmendDispatch { order_id: 100 })
                .is_ok()
        );
        assert!(state.order(100).unwrap().pending_amend.is_some());
        assert_eq!(
            state.order_view(100).unwrap().amend,
            Some(OutboxState::Done)
        );
        state.validate().unwrap();

        assert!(
            state
                .apply(&PerpCommand::ConfirmAmend { order_id: 100 })
                .is_ok()
        );
        let amended = state.order(100).unwrap();
        assert_eq!(amended.price, Fixed::from_units(101));
        assert_eq!(amended.volume, Fixed::from_units(2));
        assert_eq!(amended.hold_amount, Fixed::from_units(21));
        assert!(amended.pending_amend.is_none());
        assert_eq!(
            state.order_view(100).unwrap().amend,
            Some(OutboxState::Done)
        );
        // Duplicate confirmation is idempotent.
        assert!(
            state
                .apply(&PerpCommand::ConfirmAmend { order_id: 100 })
                .is_ok()
        );
        assert_eq!(state.available(7, 2), Fixed::from_units(979));
        assert_eq!(state.held(7, 2), Fixed::from_units(21));
        state.validate().unwrap();
    }

    #[test]
    fn amend_release_waits_for_confirm_and_reject_restores_the_delta() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&place(100, 7, OrderSide::Buy, 100, 2, 10, false, 101, 20))
                .is_ok()
        );
        assert!(state.apply(&bind(100, 1)).is_ok());

        assert!(
            state
                .apply(&PerpCommand::AmendPerpIntent {
                    order_id: 100,
                    new_price: Fixed::from_units(100),
                    new_volume: Fixed::from_units(1),
                    new_hold_amount: Fixed::from_units(10),
                })
                .is_ok()
        );
        assert_eq!(state.available(7, 2), Fixed::from_units(980));
        assert_eq!(state.held(7, 2), Fixed::from_units(20));
        assert!(
            state
                .apply(&PerpCommand::ConfirmAmend { order_id: 100 })
                .is_ok()
        );
        assert_eq!(state.available(7, 2), Fixed::from_units(990));
        assert_eq!(state.held(7, 2), Fixed::from_units(10));
        assert_eq!(state.order(100).unwrap().volume, Fixed::from_units(1));

        // An increase reserves immediately; a rejection releases the delta.
        assert!(
            state
                .apply(&PerpCommand::AmendPerpIntent {
                    order_id: 100,
                    new_price: Fixed::from_units(100),
                    new_volume: Fixed::from_units(2),
                    new_hold_amount: Fixed::from_units(20),
                })
                .is_ok()
        );
        assert_eq!(state.available(7, 2), Fixed::from_units(980));
        assert_eq!(state.held(7, 2), Fixed::from_units(20));
        assert!(
            state
                .apply(&PerpCommand::RejectAmend { order_id: 100 })
                .is_ok()
        );
        assert_eq!(state.available(7, 2), Fixed::from_units(990));
        assert_eq!(state.held(7, 2), Fixed::from_units(10));
        let restored = state.order(100).unwrap();
        assert_eq!(restored.volume, Fixed::from_units(1));
        assert_eq!(restored.hold_amount, Fixed::from_units(10));
        assert!(restored.pending_amend.is_none());
        assert_eq!(
            state.order_view(100).unwrap().amend,
            Some(OutboxState::Dead)
        );
        state.validate().unwrap();
    }

    #[test]
    fn amended_event_confirms_pending_terms_and_moves_the_sequence() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&place(100, 7, OrderSide::Buy, 100, 2, 10, false, 101, 20))
                .is_ok()
        );
        assert!(state.apply(&bind(100, 1)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::AmendPerpIntent {
                    order_id: 100,
                    new_price: Fixed::from_units(101),
                    new_volume: Fixed::from_units(2),
                    new_hold_amount: Fixed::from_units(21),
                })
                .is_ok()
        );

        let event = amended_event(1, 1, 2, 101, 2);
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![event],
                })
                .is_ok()
        );
        let order = state.order(100).unwrap();
        assert_eq!(order.price, Fixed::from_units(101));
        assert_eq!(order.volume, Fixed::from_units(2));
        assert_eq!(order.engine_sequence, Some(2));
        assert!(order.pending_amend.is_none());
        assert_eq!(
            state.order_view(100).unwrap().amend,
            Some(OutboxState::Done)
        );
        assert!(state.order_by_sequence(1, 1).is_none());
        assert_eq!(state.order_by_sequence(1, 2).unwrap().order.id, 100);
        state.validate().unwrap();
    }

    #[test]
    fn rejected_cancel_keeps_the_resting_order_open() {
        let mut state = PerpState::default();
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec: spec() })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::CreditCollateral {
                    transfer_id: 1,
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(1_000),
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&place(100, 7, OrderSide::Buy, 100, 1, 10, false, 101, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(100, 1)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::CancelPerpIntent { order_id: 100 })
                .is_ok()
        );
        let rejected = PerpEvent {
            event_id: EventId {
                log_index: 1,
                ordinal: 0,
            },
            kind: PerpEventKind::Rejected,
            order_sequence: 1,
            counterparty_sequence: None,
            previous_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::ZERO,
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
        };
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![rejected],
                })
                .is_ok()
        );
        let view = state.order_view(100).unwrap();
        assert_eq!(view.order.state, OrderState::Open);
        assert!(!view.order.cancel_pending);
        assert_eq!(view.cancel, Some(OutboxState::Dead));
        assert_eq!(state.held(7, 2), Fixed::from_units(10));
        state.validate().unwrap();
    }

    #[test]
    fn outbox_claims_lease_renew_expire_and_filter_by_target() {
        let mut state = PerpState::default();
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec: spec() })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::CreditCollateral {
                    transfer_id: 1,
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(1_000),
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&place(200, 7, OrderSide::Buy, 100, 1, 10, false, 201, 10))
                .is_ok()
        );
        let first = state.claim_outbox(11, 1_000, 100, 10, &[]);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].order_id, 200);
        assert_eq!(first[0].attempts, 0);
        let lease = state.outbox_lease(200, OutboxKind::Submit).unwrap();
        assert_eq!(lease.owner, 11);
        assert_eq!(lease.expires_at_ms, 1_100);
        assert_eq!(state.stats().outbox_leases, 1);

        // Another worker cannot take an unexpired lease.
        assert!(state.claim_outbox(22, 1_050, 100, 10, &[]).is_empty());
        // The owner renews and sees the claim already recorded.
        let renewed = state.claim_outbox(11, 1_050, 100, 10, &[]);
        assert_eq!(renewed.len(), 1);
        assert_eq!(renewed[0].attempts, 1);
        // At expiry another worker takes it and sees two prior claims.
        let expired = state.claim_outbox(22, 1_150, 100, 10, &[]);
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].attempts, 2);
        assert_eq!(
            state.outbox_lease(200, OutboxKind::Submit).unwrap().owner,
            22
        );

        // A target filter that does not match the instrument yields nothing.
        assert!(state.claimable_outbox(33, 2_000, 10, &[2]).is_empty());
        assert_eq!(state.claimable_outbox(33, 2_000, 10, &[1]).len(), 1);

        // Binding finishes the record and releases the lease.
        assert!(state.apply(&bind(200, 1)).is_ok());
        assert!(state.outbox_lease(200, OutboxKind::Submit).is_none());
        assert!(state.claim_outbox(33, 2_000, 100, 10, &[]).is_empty());
        assert_eq!(state.stats().outbox_leases, 0);
        state.validate().unwrap();
    }

    #[test]
    fn outbox_lease_survives_a_canonical_round_trip() {
        let mut state = PerpState::default();
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec: spec() })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::CreditCollateral {
                    transfer_id: 1,
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(1_000),
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&place(100, 7, OrderSide::Buy, 100, 1, 10, false, 101, 10))
                .is_ok()
        );
        assert_eq!(state.claim_outbox(11, 1_000, 100, 10, &[]).len(), 1);
        let hash = state.state_hash();
        let reloaded = PerpState::from_canonical(state.canonical());
        assert_eq!(reloaded.state_hash(), hash);
        assert_eq!(
            reloaded
                .outbox_lease(100, OutboxKind::Submit)
                .unwrap()
                .owner,
            11
        );
        reloaded.validate().unwrap();
    }

    #[test]
    fn margin_lifecycle_moves_hold_to_position_and_releases_on_close() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(20, 8, OrderSide::Sell, 100, 1, 10, false, 22, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(10, 1)).is_ok());
        assert!(state.apply(&bind(20, 2)).is_ok());
        let response = state.apply(&PerpCommand::ApplyPerpEvents {
            target: 1,
            engine_id: 1,
            events: vec![fill(1, 1, 2, OrderSide::Buy, 100, 1)],
        });
        assert!(response.is_ok(), "{response:?}");

        for user in [7u64, 8u64] {
            let view = state.position_view(user, 1).unwrap();
            assert_eq!(view.position.margin, Fixed::from_units(10));
            assert_eq!(state.held(user, 2), Fixed::from_units(10));
            assert_eq!(state.available(user, 2), Fixed::from_units(990));
        }
        assert_eq!(state.stats().positions, 2);
        assert_eq!(
            state.instrument_risk(1).unwrap().open_interest,
            Fixed::from_units(2)
        );
        let candidates = state.liquidation_candidates(1, Fixed::from_units(80), 10);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].user, 7);
        assert!(candidates[0].health < Fixed::from_units(1));

        assert!(
            state
                .apply(&place(30, 7, OrderSide::Sell, 110, 1, 10, true, 32, 10))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(40, 8, OrderSide::Buy, 110, 1, 10, true, 42, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(30, 3)).is_ok());
        assert!(state.apply(&bind(40, 4)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(2, 3, 4, OrderSide::Sell, 110, 1)],
                })
                .is_ok()
        );

        assert_eq!(
            state.position_view(7, 1).unwrap().position.size,
            Fixed::ZERO
        );
        assert_eq!(
            state.position_view(8, 1).unwrap().position.size,
            Fixed::ZERO
        );
        assert_eq!(
            state.position_view(7, 1).unwrap().position.margin,
            Fixed::ZERO
        );
        assert_eq!(state.held(7, 2), Fixed::ZERO);
        assert_eq!(state.held(8, 2), Fixed::ZERO);
        assert_eq!(state.available(7, 2), Fixed::from_units(1_010));
        assert_eq!(state.available(8, 2), Fixed::from_units(990));
        assert_eq!(state.stats().positions, 0);
        assert_eq!(state.instrument_risk(1).unwrap().open_interest, Fixed::ZERO);
        assert!(
            state
                .liquidation_candidates(1, Fixed::from_units(100), 10)
                .is_empty()
        );
        state.validate().unwrap();
    }

    #[test]
    fn partial_close_releases_proportional_margin_and_realizes_pnl() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&place(10, 7, OrderSide::Buy, 100, 2, 10, false, 12, 20))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(20, 8, OrderSide::Sell, 100, 2, 10, false, 22, 20))
                .is_ok()
        );
        assert!(state.apply(&bind(10, 1)).is_ok());
        assert!(state.apply(&bind(20, 2)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(1, 1, 2, OrderSide::Buy, 100, 2)],
                })
                .is_ok()
        );
        assert_eq!(
            state.position_view(7, 1).unwrap().position.margin,
            Fixed::from_units(20)
        );

        assert!(
            state
                .apply(&place(30, 7, OrderSide::Sell, 110, 1, 10, true, 32, 10))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(40, 8, OrderSide::Buy, 110, 1, 10, true, 42, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(30, 3)).is_ok());
        assert!(state.apply(&bind(40, 4)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(2, 3, 4, OrderSide::Sell, 110, 1)],
                })
                .is_ok()
        );
        let partial = state.position_view(7, 1).unwrap().position;
        assert_eq!(partial.size, Fixed::from_units(1));
        assert_eq!(partial.margin, Fixed::from_units(10));
        assert_eq!(partial.entry_price, Fixed::from_units(100));
        assert_eq!(partial.realized_pnl, Fixed::from_units(10));
        assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
        assert_eq!(state.held(7, 2), Fixed::from_units(10));

        assert!(
            state
                .apply(&place(50, 7, OrderSide::Sell, 90, 1, 10, true, 52, 10))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(60, 8, OrderSide::Buy, 90, 1, 10, true, 62, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(50, 5)).is_ok());
        assert!(state.apply(&bind(60, 6)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(3, 5, 6, OrderSide::Sell, 90, 1)],
                })
                .is_ok()
        );
        let closed = state.position_view(7, 1).unwrap().position;
        assert_eq!(closed.size, Fixed::ZERO);
        assert_eq!(closed.margin, Fixed::ZERO);
        assert_eq!(closed.realized_pnl, Fixed::ZERO);
        assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
        assert_eq!(state.held(7, 2), Fixed::ZERO);
        state.validate().unwrap();
    }

    #[test]
    fn full_close_releases_the_entire_position_margin() {
        let mut state = two_user_state();
        let price = Fixed::from_raw(100_000_000_000_000_000_010);
        let volume = Fixed::from_raw(300_000_000_000_000_000);
        let hold = Fixed::from_raw(10_100_000_000_000_000_000);
        let place = |order_id: OrderId,
                     user: UserId,
                     side: OrderSide,
                     reduce_only: bool,
                     hold_id: HoldId| {
            PerpCommand::PlacePerpIntent {
                order_id,
                client_key: order_id,
                user,
                instrument: 1,
                side,
                price,
                volume,
                leverage: 3,
                reduce_only,
                hold_id,
                hold_amount: hold,
                engine_order: engine_order(side, price, volume),
            }
        };
        assert!(
            state
                .apply(&place(10, 7, OrderSide::Buy, false, 12))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(20, 8, OrderSide::Sell, false, 22))
                .is_ok()
        );
        assert!(state.apply(&bind(10, 1)).is_ok());
        assert!(state.apply(&bind(20, 2)).is_ok());
        let fill =
            |log_index: u64, order_sequence: u64, counterparty_sequence: u64, side: OrderSide| {
                PerpEvent {
                    event_id: EventId {
                        log_index,
                        ordinal: 0,
                    },
                    kind: PerpEventKind::Fill,
                    order_sequence,
                    counterparty_sequence: Some(counterparty_sequence),
                    previous_sequence: None,
                    side,
                    price,
                    volume,
                    notional: price * volume,
                    taker_fee: Fixed::ZERO,
                    maker_fee: Fixed::ZERO,
                }
            };
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(1, 1, 2, OrderSide::Buy)],
                })
                .is_ok()
        );
        let opened = state.position_view(7, 1).unwrap().position;
        assert_eq!(opened.size, volume);
        // 100.00000000000000001 * 0.3 / 3
        assert_eq!(opened.margin, Fixed::from_raw(10_000_000_000_000_000_001));
        state.validate().unwrap();

        assert!(
            state
                .apply(&place(30, 7, OrderSide::Sell, true, 32))
                .is_ok()
        );
        assert!(state.apply(&place(40, 8, OrderSide::Buy, true, 42)).is_ok());
        assert!(state.apply(&bind(30, 3)).is_ok());
        assert!(state.apply(&bind(40, 4)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(2, 3, 4, OrderSide::Sell)],
                })
                .is_ok()
        );
        let closed = state.position_view(7, 1).unwrap().position;
        assert_eq!(closed.size, Fixed::ZERO);
        assert_eq!(closed.margin, Fixed::ZERO);
        assert_eq!(state.held(7, 2), Fixed::ZERO);
        state.validate().unwrap();
    }

    #[test]
    fn flip_replaces_entry_margin_and_funding_basis() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(20, 8, OrderSide::Sell, 100, 1, 10, false, 22, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(10, 1)).is_ok());
        assert!(state.apply(&bind(20, 2)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(1, 1, 2, OrderSide::Buy, 100, 1)],
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::BeginFundingSweep {
                    instrument: 1,
                    funding_epoch: 1,
                    funding_index: Fixed::from_units(2),
                    timestamp_ms: 1,
                })
                .is_ok()
        );

        assert!(
            state
                .apply(&place(30, 7, OrderSide::Sell, 110, 2, 10, false, 32, 22))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(40, 8, OrderSide::Buy, 110, 2, 10, false, 42, 22))
                .is_ok()
        );
        assert!(state.apply(&bind(30, 3)).is_ok());
        assert!(state.apply(&bind(40, 4)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(2, 3, 4, OrderSide::Sell, 110, 2)],
                })
                .is_ok()
        );

        let flipped = state.position_view(7, 1).unwrap().position;
        assert_eq!(flipped.size, Fixed::from_units(-1));
        assert_eq!(flipped.entry_price, Fixed::from_units(110));
        assert_eq!(flipped.margin, Fixed::from_units(11));
        assert_eq!(flipped.realized_pnl, Fixed::from_units(10));
        assert_eq!(flipped.funding_index, Fixed::from_units(2));
        // The flip also settles the long's accrued 2.0 funding before it
        // reopens the short at the current index.
        assert_eq!(state.available(7, 2), Fixed::from_units(997));
        assert_eq!(state.held(7, 2), Fixed::from_units(11));
        assert_eq!(
            state.instrument_risk(1).unwrap().open_interest,
            Fixed::from_units(2)
        );
        assert_eq!(state.stats().positions, 2);
        state.validate().unwrap();
    }

    #[test]
    fn price_improvement_tops_up_margin_from_available() {
        let mut state = two_user_state();
        // A resting buy at 110 is the maker; a marketable sell at 100 is the
        // taker. It fills at 110, so the taker needs 11 margin although its
        // hold was posted for 10.
        assert!(
            state
                .apply(&place(10, 8, OrderSide::Buy, 110, 1, 10, false, 12, 11))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(20, 7, OrderSide::Sell, 100, 1, 10, false, 22, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(10, 1)).is_ok());
        assert!(state.apply(&bind(20, 2)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(1, 2, 1, OrderSide::Sell, 110, 1)],
                })
                .is_ok()
        );
        let short = state.position_view(7, 1).unwrap().position;
        assert_eq!(short.size, Fixed::from_units(-1));
        assert_eq!(short.entry_price, Fixed::from_units(110));
        assert_eq!(short.margin, Fixed::from_units(11));
        assert_eq!(state.available(7, 2), Fixed::from_units(989));
        assert_eq!(state.held(7, 2), Fixed::from_units(11));
        let long = state.position_view(8, 1).unwrap().position;
        assert_eq!(long.entry_price, Fixed::from_units(110));
        assert_eq!(long.margin, Fixed::from_units(11));
        assert_eq!(state.available(8, 2), Fixed::from_units(989));
        state.validate().unwrap();
    }

    #[test]
    fn liquidation_index_returns_crossed_positions_nearest_first() {
        let state = PerpState::from_canonical(canonical(
            vec![
                position(1, 1, 100, 10, 95),
                position(2, 1, 100, 10, 90),
                position(3, -1, 100, 10, 105),
                position(4, -1, 100, 10, 110),
                position(5, 1, 100, 10, 92),
            ],
            Vec::new(),
        ));
        let users = |mark: u64, limit: usize| -> Vec<UserId> {
            state
                .liquidation_candidates(1, Fixed::from_units(i128::from(mark)), limit)
                .into_iter()
                .map(|risk| risk.user)
                .collect()
        };
        assert_eq!(users(89, 10), vec![2, 5, 1]);
        assert_eq!(users(89, 2), vec![2, 5]);
        assert_eq!(users(91, 10), vec![5, 1]);
        assert_eq!(users(94, 10), vec![1]);
        assert_eq!(users(96, 10), Vec::<UserId>::new());
        assert_eq!(users(106, 10), vec![3]);
        assert_eq!(users(111, 10), vec![4, 3]);
        assert_eq!(users(100, 10), Vec::<UserId>::new());
        assert_eq!(
            state.instrument_risk(1).unwrap().open_interest,
            Fixed::from_units(5)
        );
        state.validate().unwrap();
    }

    #[test]
    fn funding_sweep_accrues_the_index_in_bounded_idempotent_chunks() {
        let mut state = PerpState::from_canonical(canonical(
            vec![
                position(1, 2, 100, 10, 90),
                position(2, -1, 100, 10, 110),
                position(3, 3, 100, 10, 90),
            ],
            credit_accounts(&[1, 2, 3], 1_000),
        ));
        assert!(
            state
                .apply(&PerpCommand::BeginFundingSweep {
                    instrument: 1,
                    funding_epoch: 1,
                    funding_index: Fixed::from_units(2),
                    timestamp_ms: 1,
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::SettleFundingChunk {
                    instrument: 1,
                    funding_epoch: 1,
                    chunk_id: 1,
                    funding_index: Fixed::from_units(2),
                    max_positions: 2,
                })
                .is_ok()
        );
        let sweep = state.funding_sweep_view(1, 1).unwrap();
        assert_eq!(sweep.settled, 2);
        assert!(!sweep.done);
        assert_eq!(state.available(1, 2), Fixed::from_units(1_000));
        assert_eq!(state.available(2, 2), Fixed::from_units(1_000));
        assert_eq!(
            state.position_view(1, 1).unwrap().position.margin,
            Fixed::from_units(6)
        );
        assert_eq!(
            state.position_view(1, 1).unwrap().position.margin,
            state.held(1, 2)
        );
        assert_eq!(
            state.position_view(2, 1).unwrap().position.margin,
            Fixed::from_units(12)
        );
        assert_eq!(
            state.position_view(2, 1).unwrap().position.margin,
            state.held(2, 2)
        );
        assert_eq!(
            state
                .accounts
                .get(&AccountKey::funding(2))
                .map_or(Fixed::ZERO, |buckets| buckets.available),
            Fixed::from_units(2)
        );
        // A new epoch is rejected until the current sweep completes.
        assert!(matches!(
            state
                .apply(&PerpCommand::BeginFundingSweep {
                    instrument: 1,
                    funding_epoch: 2,
                    funding_index: Fixed::from_units(3),
                    timestamp_ms: 2,
                })
                .outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::StaleFunding
            }
        ));

        // A duplicate chunk id is a no-op.
        assert!(
            state
                .apply(&PerpCommand::SettleFundingChunk {
                    instrument: 1,
                    funding_epoch: 1,
                    chunk_id: 1,
                    funding_index: Fixed::from_units(2),
                    max_positions: 2,
                })
                .is_ok()
        );
        assert_eq!(
            state.position_view(1, 1).unwrap().position.margin,
            Fixed::from_units(6)
        );

        assert!(
            state
                .apply(&PerpCommand::SettleFundingChunk {
                    instrument: 1,
                    funding_epoch: 1,
                    chunk_id: 2,
                    funding_index: Fixed::from_units(2),
                    max_positions: 2,
                })
                .is_ok()
        );
        let sweep = state.funding_sweep_view(1, 1).unwrap();
        assert_eq!(sweep.settled, 3);
        assert!(sweep.done);
        assert_eq!(
            state.position_view(3, 1).unwrap().position.margin,
            Fixed::from_units(4)
        );
        assert_eq!(
            state.position_view(3, 1).unwrap().position.margin,
            state.held(3, 2)
        );
        for user in [1u64, 2, 3] {
            assert_eq!(
                state.position_view(user, 1).unwrap().position.funding_index,
                Fixed::from_units(2)
            );
        }
        assert_eq!(
            state
                .accounts
                .get(&AccountKey::funding(2))
                .map_or(Fixed::ZERO, |buckets| buckets.available),
            Fixed::from_units(8)
        );

        // A later epoch accrues only the delta.
        assert!(
            state
                .apply(&PerpCommand::BeginFundingSweep {
                    instrument: 1,
                    funding_epoch: 2,
                    funding_index: Fixed::from_units(3),
                    timestamp_ms: 2,
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::SettleFundingChunk {
                    instrument: 1,
                    funding_epoch: 2,
                    chunk_id: 1,
                    funding_index: Fixed::from_units(3),
                    max_positions: 10,
                })
                .is_ok()
        );
        assert_eq!(
            state.position_view(1, 1).unwrap().position.margin,
            Fixed::from_units(4)
        );
        assert_eq!(
            state.position_view(2, 1).unwrap().position.margin,
            Fixed::from_units(13)
        );
        assert_eq!(
            state.position_view(3, 1).unwrap().position.margin,
            Fixed::from_units(1)
        );
        assert_eq!(state.available(1, 2), Fixed::from_units(1_000));
        assert_eq!(state.available(2, 2), Fixed::from_units(1_000));
        assert_eq!(state.available(3, 2), Fixed::from_units(1_000));
        assert_eq!(
            state
                .accounts
                .get(&AccountKey::funding(2))
                .map_or(Fixed::ZERO, |buckets| buckets.available),
            Fixed::from_units(12)
        );
        assert_eq!(state.funding_view(1).unwrap().epoch, 2);
        assert_eq!(state.funding_view(1).unwrap().index, Fixed::from_units(3));

        // Stale epoch and stale funding index are rejected.
        assert!(matches!(
            state
                .apply(&PerpCommand::SettleFundingChunk {
                    instrument: 1,
                    funding_epoch: 1,
                    chunk_id: 3,
                    funding_index: Fixed::from_units(2),
                    max_positions: 2,
                })
                .outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::StaleFunding
            }
        ));
        assert!(matches!(
            state
                .apply(&PerpCommand::BeginFundingSweep {
                    instrument: 1,
                    funding_epoch: 2,
                    funding_index: Fixed::from_units(4),
                    timestamp_ms: 3,
                })
                .outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::StaleFunding
            }
        ));
        assert!(
            state
                .apply(&PerpCommand::EndFundingSweep {
                    instrument: 1,
                    funding_epoch: 2,
                })
                .is_ok()
        );
        state.validate().unwrap();
    }

    #[test]
    fn canonical_round_trip_restores_funding_marks_and_risk_index() {
        let mut state = PerpState::from_canonical(canonical(
            vec![position(1, 1, 100, 10, 90), position(2, -1, 100, 10, 110)],
            Vec::new(),
        ));
        assert!(
            state
                .apply(&PerpCommand::SetMarkCheckpoint {
                    epoch: 1,
                    marks: vec![(
                        1,
                        MarkPoint {
                            index: Fixed::from_units(99),
                            mark: Fixed::from_units(98),
                            timestamp_ms: 7,
                        }
                    )],
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::BeginFundingSweep {
                    instrument: 1,
                    funding_epoch: 1,
                    funding_index: Fixed::from_units(1),
                    timestamp_ms: 8,
                })
                .is_ok()
        );
        let hash = state.state_hash();
        let reloaded = PerpState::from_canonical(state.canonical());
        assert_eq!(reloaded.state_hash(), hash);
        assert_eq!(reloaded.mark_view(1).unwrap().mark, Fixed::from_units(98));
        assert_eq!(
            reloaded.funding_view(1).unwrap().index,
            Fixed::from_units(1)
        );
        assert_eq!(
            reloaded.funding_sweep_view(1, 1).unwrap().index,
            Fixed::from_units(1)
        );
        assert_eq!(reloaded.insurance_view(1).unwrap().balance, Fixed::ZERO);
        let risk = reloaded.instrument_risk(1).unwrap();
        assert_eq!(risk.open_interest, Fixed::from_units(2));
        assert_eq!(risk.positions, 2);
        assert_eq!(risk.mark.unwrap().index, Fixed::from_units(99));
        assert_eq!(
            reloaded
                .liquidation_candidates(1, Fixed::from_units(89), 10)
                .len(),
            1
        );
        assert_eq!(
            reloaded
                .liquidation_candidates(1, Fixed::from_units(111), 10)
                .len(),
            1
        );
        reloaded.validate().unwrap();
    }

    #[test]
    fn closing_between_sweeps_settles_accrued_funding_on_the_closed_quantity() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(20, 8, OrderSide::Sell, 100, 1, 10, false, 22, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(10, 1)).is_ok());
        assert!(state.apply(&bind(20, 2)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(1, 1, 2, OrderSide::Buy, 100, 1)],
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::BeginFundingSweep {
                    instrument: 1,
                    funding_epoch: 1,
                    funding_index: Fixed::from_units(2),
                    timestamp_ms: 1,
                })
                .is_ok()
        );
        // Close both sides before any chunk settles: the long pays 2 and the
        // short receives 2 from the funding account.
        assert!(
            state
                .apply(&place(30, 7, OrderSide::Sell, 100, 1, 10, true, 32, 10))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(40, 8, OrderSide::Buy, 100, 1, 10, true, 42, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(30, 3)).is_ok());
        assert!(state.apply(&bind(40, 4)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(2, 3, 4, OrderSide::Sell, 100, 1)],
                })
                .is_ok()
        );
        assert_eq!(state.available(7, 2), Fixed::from_units(998));
        assert_eq!(state.available(8, 2), Fixed::from_units(1_002));
        // Long pays 2 and short receives 2, so the funding account nets to 0.
        assert_eq!(
            state
                .accounts
                .get(&AccountKey::funding(2))
                .map_or(Fixed::ZERO, |buckets| buckets.available),
            Fixed::ZERO
        );
        let sweep = state.funding_sweep_view(1, 1).unwrap();
        assert_eq!(sweep.settled, 0);
        assert!(!sweep.done);
        assert!(
            state
                .apply(&PerpCommand::SettleFundingChunk {
                    instrument: 1,
                    funding_epoch: 1,
                    chunk_id: 1,
                    funding_index: Fixed::from_units(2),
                    max_positions: 10,
                })
                .is_ok()
        );
        assert_eq!(state.available(7, 2), Fixed::from_units(998));
        assert_eq!(state.available(8, 2), Fixed::from_units(1_002));
        state.validate().unwrap();
    }

    #[test]
    fn insurance_pool_is_registered_once_per_spec_pool() {
        let mut state = PerpState::default();
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec: spec() })
                .is_ok()
        );
        let mut second = spec();
        second.instrument_id = 2;
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec: second })
                .is_ok()
        );
        assert_eq!(state.stats().insurance_pools, 1);
        assert_eq!(state.insurance_view(1).unwrap().balance, Fixed::ZERO);
        assert!(state.insurance_view(9).is_none());
    }

    #[test]
    fn deterministic_replay_reproduces_the_state_hash() {
        let run = || {
            let mut state = two_user_state();
            assert!(
                state
                    .apply(&place(10, 7, OrderSide::Buy, 100, 2, 10, false, 12, 20))
                    .is_ok()
            );
            assert!(
                state
                    .apply(&place(20, 8, OrderSide::Sell, 100, 2, 10, false, 22, 20))
                    .is_ok()
            );
            assert!(state.apply(&bind(10, 1)).is_ok());
            assert!(state.apply(&bind(20, 2)).is_ok());
            assert!(
                state
                    .apply(&PerpCommand::ApplyPerpEvents {
                        target: 1,
                        engine_id: 1,
                        events: vec![fill(1, 1, 2, OrderSide::Buy, 100, 2)],
                    })
                    .is_ok()
            );
            assert!(
                state
                    .apply(&PerpCommand::SetMarkCheckpoint {
                        epoch: 1,
                        marks: vec![(
                            1,
                            MarkPoint {
                                index: Fixed::from_units(100),
                                mark: Fixed::from_units(99),
                                timestamp_ms: 5,
                            }
                        )],
                    })
                    .is_ok()
            );
            assert!(
                state
                    .apply(&PerpCommand::BeginFundingSweep {
                        instrument: 1,
                        funding_epoch: 1,
                        funding_index: Fixed::from_units(1),
                        timestamp_ms: 6,
                    })
                    .is_ok()
            );
            assert!(
                state
                    .apply(&PerpCommand::SettleFundingChunk {
                        instrument: 1,
                        funding_epoch: 1,
                        chunk_id: 1,
                        funding_index: Fixed::from_units(1),
                        max_positions: 1,
                    })
                    .is_ok()
            );
            state.state_hash()
        };
        assert_eq!(run(), run());
    }

    #[test]
    fn open_risk_checks_fail_before_a_position_can_exceed_its_cap() {
        let state = PerpState::from_canonical(canonical(
            vec![position(7, 8, 100, 80, 90)],
            credit_accounts(&[7], 1_000),
        ));
        let mut small = spec();
        small.max_position = Fixed::from_units(10);
        let mut state = {
            // Rebuild with the tighter cap so the intent check sees it.
            let mut canonical = state.canonical();
            canonical.instruments = vec![(1, small)];
            PerpState::from_canonical(canonical)
        };
        let opened = state.apply(&place(10, 7, OrderSide::Buy, 100, 3, 10, false, 12, 30));
        assert!(matches!(
            opened.outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::PositionLimit
            }
        ));
        let reduce = state.apply(&place(11, 7, OrderSide::Sell, 100, 1, 10, true, 13, 10));
        assert!(reduce.is_ok(), "{reduce:?}");
        let oversized_reduce =
            state.apply(&place(12, 7, OrderSide::Sell, 100, 9, 10, true, 14, 10));
        assert!(matches!(
            oversized_reduce.outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::InvalidOrder
            }
        ));
        // A flip may exceed the remaining room on the old side as long as the
        // new position stays within the cap.
        let flip = state.apply(&place(15, 7, OrderSide::Sell, 100, 10, 10, false, 16, 100));
        assert!(flip.is_ok(), "{flip:?}");
    }

    fn liquidation(
        decision_id: DecisionId,
        user: UserId,
        position_seq: u64,
        volume: u64,
        mark_epoch: u64,
        mark: u64,
    ) -> PerpCommand {
        PerpCommand::StartLiquidation {
            decision_id,
            user,
            instrument: 1,
            position_seq,
            volume: Fixed::from_units(i128::from(volume)),
            mark_epoch,
            mark: Fixed::from_units(i128::from(mark)),
            reason: "test liquidation".to_string(),
            evidence: "unit".to_string(),
        }
    }

    #[test]
    fn liquidation_decision_is_idempotent_and_creates_one_market_reduce() {
        let mut state = PerpState::from_canonical(canonical(
            vec![position(7, 10, 100, 10, 90)],
            credit_accounts(&[7], 1_000),
        ));
        let response = state.apply(&liquidation(41, 7, 1, 10, 2, 89));
        let (order_id, bankruptcy) = match response.outcome {
            PerpOutcome::Liquidation {
                order_id,
                bankruptcy_price,
                volume,
                state: OrderState::PendingSubmit,
                ..
            } => {
                assert_eq!(volume, Fixed::from_units(10));
                (order_id, bankruptcy_price)
            }
            other => panic!("unexpected liquidation outcome: {other:?}"),
        };
        assert_eq!(bankruptcy, Fixed::from_units(99));
        let order = state.order(order_id).unwrap();
        assert!(order.reduce_only);
        assert_eq!(order.side, OrderSide::Sell);
        assert_eq!(
            order.engine_order.live,
            matchengine_raft::order_book::OrderType::Limit
        );
        assert_eq!(order.engine_order.tif, TimeInForce::Ioc);
        assert!(order.engine_order.price < Fixed::from_units(89));
        assert_eq!(order.hold_amount, Fixed::ZERO);
        assert_eq!(
            state.order_view(order_id).unwrap().submit,
            OutboxState::Pending
        );

        // The same decision is idempotent; a second decision for the same open
        // position conflicts.
        let retry = state.apply(&liquidation(41, 7, 1, 10, 2, 89));
        assert!(matches!(
            retry.outcome,
            PerpOutcome::Liquidation { order_id: retried, .. } if retried == order_id
        ));
        let conflict = state.apply(&liquidation(42, 7, 1, 10, 2, 89));
        assert!(matches!(
            conflict.outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::DecisionConflict
            }
        ));
        // A stale mark epoch, stale position sequence and a healthy position
        // are all rejected before a second order can be created.
        let stale_mark = state.apply(&liquidation(43, 7, 1, 10, 1, 89));
        assert!(matches!(
            stale_mark.outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::StaleMark
            }
        ));
        let stale_seq = state.apply(&liquidation(44, 7, 2, 10, 3, 89));
        assert!(matches!(
            stale_seq.outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::StalePosition
            }
        ));
        state.validate().unwrap();
    }

    #[test]
    fn partial_liquidation_keeps_the_remainder_and_a_new_sequence_re_decides() {
        let mut state = PerpState::from_canonical(canonical(
            vec![position(7, 10, 100, 10, 90)],
            credit_accounts(&[7], 1_000),
        ));
        let order_id = match state.apply(&liquidation(70, 7, 1, 5, 1, 89)).outcome {
            PerpOutcome::Liquidation { order_id, .. } => order_id,
            other => panic!("unexpected liquidation outcome: {other:?}"),
        };
        assert!(
            state
                .apply_fill_to_order(
                    order_id,
                    Fixed::from_units(100),
                    Fixed::from_units(5),
                    Fixed::ZERO,
                    2,
                )
                .is_ok()
        );
        let partial = state.position_view(7, 1).unwrap().position;
        assert_eq!(partial.size, Fixed::from_units(5));
        assert_eq!(partial.margin, Fixed::from_units(5));
        let order = state.order_view(order_id).unwrap();
        assert_eq!(order.order.state, OrderState::Filled);
        assert_eq!(order.order.filled_volume, Fixed::from_units(5));

        // The first decision fully filled its 5-unit target, so the next scan
        // uses the new position sequence for the remainder.
        let next = state.apply(&liquidation(72, 7, 2, 5, 1, 89));
        assert!(
            matches!(next.outcome, PerpOutcome::Liquidation { volume, .. } if volume == Fixed::from_units(5)),
            "{next:?}"
        );
        state.validate().unwrap();
    }

    #[test]
    fn liquidation_fill_settles_at_bankruptcy_and_moves_the_delta_to_insurance() {
        let mut state = PerpState::from_canonical(canonical(
            vec![position(7, 10, 100, 10, 90)],
            credit_accounts(&[7], 1_000),
        ));
        assert!(
            state
                .apply(&PerpCommand::FundInsurance {
                    transfer_id: 1,
                    pool: 1,
                    asset: 2,
                    amount: Fixed::from_units(100),
                })
                .is_ok()
        );
        assert_eq!(
            state.insurance_view(1).unwrap().balance,
            Fixed::from_units(100)
        );
        let order_id = match state.apply(&liquidation(50, 7, 1, 10, 1, 89)).outcome {
            PerpOutcome::Liquidation { order_id, .. } => order_id,
            other => panic!("unexpected liquidation outcome: {other:?}"),
        };
        assert!(
            state
                .apply_fill_to_order(
                    order_id,
                    Fixed::from_units(89),
                    Fixed::from_units(10),
                    Fixed::ZERO,
                    2
                )
                .is_ok()
        );
        let closed = state.position_view(7, 1).unwrap().position;
        assert_eq!(closed.size, Fixed::ZERO);
        assert_eq!(closed.margin, Fixed::ZERO);
        assert_eq!(closed.realized_pnl, Fixed::from_units(-10));
        assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
        // Actual 89 vs bankruptcy 99 loses 100 more; the pool absorbs it.
        assert_eq!(state.insurance_view(1).unwrap().balance, Fixed::ZERO);
        state.validate().unwrap();
    }

    #[test]
    fn a_better_than_bankruptcy_fill_surplus_goes_to_the_pool() {
        let mut state = PerpState::from_canonical(canonical(
            vec![position(7, 10, 100, 10, 90)],
            credit_accounts(&[7], 1_000),
        ));
        let order_id = match state.apply(&liquidation(51, 7, 1, 10, 1, 89)).outcome {
            PerpOutcome::Liquidation { order_id, .. } => order_id,
            other => panic!("unexpected liquidation outcome: {other:?}"),
        };
        assert!(
            state
                .apply_fill_to_order(
                    order_id,
                    Fixed::from_units(101),
                    Fixed::from_units(10),
                    Fixed::ZERO,
                    2
                )
                .is_ok()
        );
        // User is settled at 99 (net 0); the 20 actual-vs-bankruptcy surplus
        // is credited to the insurance pool.
        assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
        assert_eq!(
            state.insurance_view(1).unwrap().balance,
            Fixed::from_units(20)
        );
        state.validate().unwrap();
    }

    #[test]
    fn insurance_depletion_falls_back_to_adl_margin_clawback() {
        let mut state = PerpState::from_canonical(canonical(
            vec![
                position(7, 10, 100, 10, 90),
                position(8, -10, 100, 100, 111),
            ],
            credit_accounts(&[7, 8], 1_000),
        ));
        assert!(
            state
                .apply(&PerpCommand::FundInsurance {
                    transfer_id: 1,
                    pool: 1,
                    asset: 2,
                    amount: Fixed::from_units(40),
                })
                .is_ok()
        );
        let order_id = match state.apply(&liquidation(52, 7, 1, 10, 1, 89)).outcome {
            PerpOutcome::Liquidation { order_id, .. } => order_id,
            other => panic!("unexpected liquidation outcome: {other:?}"),
        };
        assert!(
            state
                .apply_fill_to_order(
                    order_id,
                    Fixed::from_units(89),
                    Fixed::from_units(10),
                    Fixed::ZERO,
                    2
                )
                .is_ok()
        );
        // The 100 deficit consumes the 40 pool and 60 of the profitable
        // short's 100 margin.
        assert_eq!(state.insurance_view(1).unwrap().balance, Fixed::ZERO);
        assert_eq!(
            state.position_view(8, 1).unwrap().position.margin,
            Fixed::from_units(40)
        );
        assert_eq!(state.held(8, 2), Fixed::from_units(40));
        let adl = state
            .decisions
            .values()
            .find(|record| record.trigger_kind == TriggerKind::Adl)
            .cloned()
            .expect("ADL decision");
        assert_eq!(adl.user, 8);
        assert_eq!(adl.trigger_price, Fixed::from_units(60));
        state.validate().unwrap();
    }

    #[test]
    fn unbound_lifecycle_events_advance_the_cursor_but_unbound_fills_block() {
        let mut state = two_user_state();
        let cancelled = PerpEvent {
            event_id: EventId {
                log_index: 40,
                ordinal: 0,
            },
            kind: PerpEventKind::Cancelled,
            order_sequence: 999,
            counterparty_sequence: None,
            previous_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::ZERO,
            volume: Fixed::ZERO,
            notional: Fixed::ZERO,
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
        };
        let response = state.apply(&PerpCommand::ApplyPerpEvents {
            target: 1,
            engine_id: 1,
            events: vec![cancelled],
        });
        match response.outcome {
            PerpOutcome::Ingested {
                applied, cursor, ..
            } => {
                assert_eq!(applied, 1);
                assert_eq!(
                    cursor,
                    EventId {
                        log_index: 40,
                        ordinal: 0
                    }
                );
            }
            other => panic!("unexpected outcome: {other:?}"),
        }

        let fill = fill(41, 998, 997, OrderSide::Buy, 100, 1);
        let response = state.apply(&PerpCommand::ApplyPerpEvents {
            target: 1,
            engine_id: 1,
            events: vec![fill],
        });
        assert!(matches!(
            response.outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::UnknownSequence
            }
        ));
        state.validate().unwrap();
    }

    #[test]
    fn funding_shortfall_is_covered_by_adl_at_the_sweep_boundary() {
        let mut state = PerpState::from_canonical(canonical(
            vec![
                position(7, 10, 100, 1, 90),
                position(8, -10, 100, 1_000, 111),
            ],
            credit_accounts(&[7, 8], 1_000),
        ));
        assert!(
            state
                .apply(&PerpCommand::SetMarkCheckpoint {
                    epoch: 1,
                    marks: vec![(
                        1,
                        MarkPoint {
                            index: Fixed::from_units(90),
                            mark: Fixed::from_units(90),
                            timestamp_ms: 1,
                        },
                    )],
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::BeginFundingSweep {
                    instrument: 1,
                    funding_epoch: 1,
                    funding_index: Fixed::from_units(2),
                    timestamp_ms: 1,
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::SettleFundingChunk {
                    instrument: 1,
                    funding_epoch: 1,
                    chunk_id: 1,
                    funding_index: Fixed::from_units(2),
                    max_positions: 10,
                })
                .is_ok()
        );
        // The long can only pay 1 of its 20 owed; the funding account is short
        // 19 until End covers it from the profitable short's margin.
        assert_eq!(
            state
                .accounts
                .get(&AccountKey::funding(2))
                .map_or(Fixed::ZERO, |buckets| buckets.available),
            Fixed::from_units(-19)
        );
        assert!(
            state
                .apply(&PerpCommand::EndFundingSweep {
                    instrument: 1,
                    funding_epoch: 1,
                })
                .is_ok()
        );
        assert_eq!(
            state
                .accounts
                .get(&AccountKey::funding(2))
                .map_or(Fixed::ZERO, |buckets| buckets.available),
            Fixed::ZERO
        );
        // Short margin: 1000 + 20 received - 19 ADL = 1001.
        assert_eq!(
            state.position_view(8, 1).unwrap().position.margin,
            Fixed::from_units(1_001)
        );
        assert_eq!(state.held(8, 2), Fixed::from_units(1_001));
        state.validate().unwrap();
    }
}
