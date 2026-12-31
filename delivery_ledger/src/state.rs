//! Deterministic in-memory delivery-ledger state.
//!
//! The delivery ledger is a double-entry collateral ledger plus the authoritative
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

use crate::math;
use crate::types::AccountView;
use crate::types::AssetId;
use crate::types::BRIDGE_REF_NAMESPACE;
use crate::types::BindingPage;
use crate::types::BridgeBacking;
use crate::types::BridgeDirection;
use crate::types::BridgeState;
use crate::types::BridgeStats;
use crate::types::BridgeTransfer;
use crate::types::ClientKey;
use crate::types::ConditionalOrder;
use crate::types::ConditionalState;
use crate::types::ContractId;
use crate::types::ContractSpec;
use crate::types::DecisionId;
use crate::types::DecisionRecord;
use crate::types::DeliveryCommand;
use crate::types::DeliveryContractStatus;
use crate::types::DeliveryContractType;
use crate::types::DeliveryErrorCode;
use crate::types::DeliveryEvent;
use crate::types::DeliveryEventKind;
use crate::types::DeliveryOutcome;
use crate::types::DeliveryPosting;
use crate::types::DeliveryResponse;
use crate::types::DeliverySettlement;
use crate::types::DeliverySettlementRecord;
use crate::types::DeliveryStats;
use crate::types::FillKey;
use crate::types::HoldId;
use crate::types::INSURANCE_REF_NAMESPACE;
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

/// One collateral row in the read-only status console.
#[derive(Debug, Clone, Serialize)]
pub struct AccountRow {
    pub owner: AccountOwner,
    pub asset: AssetId,
    pub available: Fixed,
    pub held: Fixed,
}

/// Per-contract liquidation index. Longs and shorts are separate price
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
/// Bounded terminal-order retention (the #43a spot pattern).
pub const MAX_TERMINAL_ORDERS: usize = 100_000;
/// Bounded terminal conditional/TP-SL records.
pub const MAX_TERMINAL_CONDITIONALS: usize = 100_000;
/// Bounded terminal collateral-bridge transfer history.
pub const MAX_TERMINAL_BRIDGE_TRANSFERS: usize = 100_000;
/// Bounded replicated sequence→cell binding log used by the D21 router.
pub const MAX_BINDINGS: usize = 1_000_000;
/// Bounded event-id dedupe window. The engine cursor skips pages older than
/// the last applied event; the ring only needs to cover same-page/overlap
/// retries, so this is far smaller than the lifetime fill count.
pub const MAX_SEEN_FILLS: usize = 262_144;
/// Maximum bytes for a decision reason or evidence string.
pub const MAX_DECISION_TEXT: usize = 512;
/// Liquidation orders live above the BFF's small client order-id range.
const LIQUIDATION_ORDER_BASE: u128 = 1 << 64;
/// Engine-order ADL orders created for a liquidation auction.
const ADL_ORDER_BASE: u128 = 1 << 65;
/// Insurance-vault backstop orders created for a liquidation auction.
const BACKSTOP_ORDER_BASE: u128 = 1 << 66;
/// Reserved synthetic user that owns backstop-vault positions. It is excluded
/// from liquidation, ADL and socialized-loss scans; its margin is held by the
/// grouped insurance pool.
pub const BACKSTOP_USER: UserId = u64::MAX - 1;
/// A checkpoint mark that moves more than this fraction of the indexed mark
/// rebuilds the ADL ranking; smaller ticks only re-check live profitability.
const ADL_INDEX_REBUILD_BPS: i128 = 100;

/// A checkpoint may re-anchor after a long gap (for example worker downtime),
/// but a recent jump beyond the contract's `max_mark_deviation_bps` is rejected.
const MARK_DEVIATION_WINDOW_MS: u64 = 300_000;

/// Deterministic ADL/socialized-loss decision id for one payer.
fn adl_decision_id(base: DecisionId, user: UserId) -> DecisionId {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"delivery-adl");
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

/// Sorted canonical snapshot representation for delivery snapshot v1
/// (`MRDLVSNAP`). There is no funding state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalState {
    pub accounts: Vec<(AccountKey, Buckets)>,
    pub holds: Vec<(HoldId, Hold)>,
    pub contracts: Vec<(ContractId, ContractSpec)>,
    pub positions: Vec<((UserId, ContractId), Position)>,
    pub orders: Vec<(OrderId, OrderIntent)>,
    pub client_keys: Vec<((UserId, ClientKey), OrderId)>,
    pub sequence_orders: Vec<((TargetId, u64), OrderId)>,
    pub outbox: Vec<((OrderId, OutboxKind), OutboxRecord)>,
    pub seen_transfers: Vec<(TransferId, TransferRecord)>,
    pub seen_fills: Vec<FillKey>,
    pub engine_cursors: Vec<((TargetId, u64), EventId)>,
    pub mark_checkpoint: Vec<(ContractId, MarkPoint)>,
    pub settlements: Vec<(ContractId, DeliverySettlement)>,
    pub settlement_records: Vec<((ContractId, UserId), DeliverySettlementRecord)>,
    pub settlement_cursor: Vec<(ContractId, Option<UserId>)>,
    pub insurance_pools: Vec<(u32, InsuranceFund)>,
    pub mark_epoch: u64,
    pub outbox_seq: u64,
    pub seq: u64,
    pub outbox_leases: Vec<((OrderId, OutboxKind), OutboxLease)>,
    pub conditionals: Vec<(OrderId, ConditionalOrder)>,
    pub conditional_client_keys: Vec<((UserId, ClientKey), OrderId)>,
    pub decisions: Vec<DecisionRecord>,
    pub target_status: Vec<(TargetId, TargetStatus)>,
    pub bindings: Vec<RouterBinding>,
    pub router_seq: u64,
    pub bridge_transfers: Vec<(TransferId, BridgeTransfer)>,
    pub bridge_backing: Vec<(AssetId, BridgeBacking)>,
    pub terminal_watermark: u64,
    pub client_order_ids: Vec<(OrderId, String)>,
}

#[derive(Debug, Clone, Default)]
pub struct DeliveryState {
    accounts: FxHashMap<AccountKey, Buckets>,
    holds: FxHashMap<HoldId, Hold>,
    contracts: FxHashMap<ContractId, ContractSpec>,
    positions: FxHashMap<(UserId, ContractId), Position>,
    /// Open volume promised to non-terminal reduce-only orders, keyed by
    /// `(user, contract, side)`. Derived from `orders`, rebuilt on load and
    /// updated on place/amend/fill/terminal so placement and amend never scan
    /// the order map.
    reduce_reserved: FxHashMap<(UserId, ContractId, OrderSide), Fixed>,
    /// Derived `(user, contract)` index for per-user position reads. Mirrors
    /// the matching engine's derived indexes: it is rebuilt from `positions`
    /// on snapshot load and never serialized.
    user_positions: BTreeSet<(UserId, ContractId)>,
    orders: FxHashMap<OrderId, OrderIntent>,
    client_keys: FxHashMap<(UserId, ClientKey), OrderId>,
    /// Durable `order_id -> original clientOrderId` mapping (snapshot v9).
    client_order_ids: FxHashMap<OrderId, String>,
    conditionals: FxHashMap<OrderId, ConditionalOrder>,
    conditional_client_keys: FxHashMap<(UserId, ClientKey), OrderId>,
    conditional_index: FxHashMap<ContractId, BTreeSet<TriggerKey>>,
    /// Derived newest-first per-user conditional index.
    user_conditionals: FxHashMap<UserId, BTreeSet<(u64, OrderId)>>,
    decisions: FxHashMap<DecisionId, DecisionRecord>,
    decision_queue: VecDeque<DecisionId>,
    sequence_orders: FxHashMap<(TargetId, u64), OrderId>,
    bindings: FxHashMap<(TargetId, u64), RouterBinding>,
    binding_log: VecDeque<RouterBinding>,
    router_seq: u64,
    target_status: FxHashMap<TargetId, TargetStatus>,
    /// Durable collateral-bridge transfer table (snapshot v6). The spot leg
    /// uses the spot Deposit/BridgeWithdraw primitives; the escrow account
    /// is a reserved spot user id, so the spot ledger schema is unchanged.
    bridge_transfers: FxHashMap<TransferId, BridgeTransfer>,
    /// Pending transfers ordered by `(created_ms, transfer_id)` for the worker.
    bridge_pending: BTreeSet<(u64, TransferId)>,
    /// Terminal transfers indexed by `(created_ms, transfer_id)` so the
    /// complete/failed read pages never scan retained history.
    bridge_complete: BTreeSet<(u64, TransferId)>,
    bridge_failed: BTreeSet<(u64, TransferId)>,
    /// Derived newest-first per-user transfer index.
    user_bridge_transfers: FxHashMap<UserId, BTreeSet<(u64, TransferId)>>,
    /// Last reconciliation observation per collateral asset.
    bridge_backing: FxHashMap<AssetId, BridgeBacking>,
    outbox: FxHashMap<(OrderId, OutboxKind), OutboxRecord>,
    /// Pending outbox records by target, ordered by sequence. Derived from
    /// `outbox`; rebuilt on load and updated on push/terminal so a claim does
    /// not sort the whole lifetime outbox.
    outbox_pending: FxHashMap<TargetId, BTreeSet<(u64, OrderId, OutboxKind)>>,
    outbox_leases: FxHashMap<(OrderId, OutboxKind), OutboxLease>,
    /// Derived `(created_seq, order_id)` index for the bounded console order
    /// page (newest first).
    order_created: BTreeSet<(u64, OrderId)>,
    /// Runtime index of retained terminal orders, oldest first.
    terminal_orders: BTreeSet<(u64, OrderId)>,
    /// Runtime index of retained terminal conditionals.
    terminal_conditionals: BTreeSet<(u64, OrderId)>,
    /// Runtime index of retained terminal bridge transfers.
    terminal_bridge_transfers: BTreeSet<(u64, TransferId)>,
    /// Highest `updated_seq` pruned from the terminal-order window.
    terminal_watermark: u64,
    seen_transfers: FxHashMap<TransferId, TransferRecord>,
    seen_fills: FxHashSet<FillKey>,
    /// Insertion order for the bounded `seen_fills` ring. Derived on load.
    seen_fill_order: VecDeque<FillKey>,
    engine_cursors: FxHashMap<(TargetId, u64), EventId>,
    mark_checkpoint: FxHashMap<ContractId, MarkPoint>,
    /// Immutable settlement price record per contract.
    settlements: FxHashMap<ContractId, DeliverySettlement>,
    /// Per-user settlement history retained after position removal.
    settlement_records: FxHashMap<(ContractId, UserId), DeliverySettlementRecord>,
    /// Paged settlement cursor per contract; removed when settlement completes.
    settlement_cursor: FxHashMap<ContractId, Option<UserId>>,
    insurance_pools: FxHashMap<u32, InsuranceFund>,
    open_interest: FxHashMap<ContractId, Fixed>,
    position_counts: FxHashMap<ContractId, u64>,
    contract_positions: FxHashMap<ContractId, std::collections::BTreeSet<UserId>>,
    risk_index: FxHashMap<ContractId, RiskIndex>,
    /// One active liquidation order per position, maintained for O(1)
    /// duplicate checks during a mass-crash scan. Rebuilt from the order and
    /// decision logs on restart; not part of the snapshot.
    active_liquidations: FxHashMap<(UserId, ContractId), OrderId>,
    /// One active ADL/backstop order per position, rebuilt from the order and
    /// decision logs. ADL orders are reduce-only closes for profitable
    /// counterparties; the backstop order is owned by `BACKSTOP_USER`.
    active_adls: FxHashMap<(UserId, ContractId), OrderId>,
    /// Profitable positions by side and leveraged PnL rank, used to pair an
    /// engine-order ADL counterparty without scanning the position map.
    /// Derived, rebuilt lazily when the mark or a position changes.
    adl_index: FxHashMap<(ContractId, OrderSide), BTreeSet<(Fixed, UserId)>>,
    adl_index_mark: FxHashMap<ContractId, Fixed>,
    adl_index_dirty: FxHashSet<ContractId>,
    mark_epoch: u64,
    outbox_seq: u64,
    seq: u64,
}

/// The subset of an order an in-page `ApplyDeliveryEvents` validation pass needs
/// after earlier events in the same page have changed it. Only touched orders,
/// sequences, bindings and position sizes are copied, so validating a page
/// does not clone the whole ledger state.
#[derive(Debug, Clone, Copy)]
struct ProjectedOrder {
    user: UserId,
    contract: ContractId,
    side: OrderSide,
    volume: Fixed,
    filled_volume: Fixed,
    reduce_only: bool,
    state: OrderState,
    pending_amend: Option<PendingAmend>,
    engine_sequence: Option<u64>,
}

impl ProjectedOrder {
    fn open_volume(self) -> Fixed {
        Fixed::from_raw(self.volume.raw().saturating_sub(self.filled_volume.raw()))
    }
}

struct PageProjection<'a> {
    state: &'a DeliveryState,
    orders: FxHashMap<OrderId, ProjectedOrder>,
    /// `None` is a tombstone for a sequence removed in this page.
    sequence_orders: FxHashMap<(TargetId, u64), Option<OrderId>>,
    /// Bindings recorded by in-page `Amended` events (or dispatcher rebinds).
    bindings: FxHashMap<(TargetId, u64), Option<OrderId>>,
    positions: FxHashMap<(UserId, ContractId), Fixed>,
}

impl<'a> PageProjection<'a> {
    fn new(state: &'a DeliveryState) -> Self {
        Self {
            state,
            orders: FxHashMap::default(),
            sequence_orders: FxHashMap::default(),
            bindings: FxHashMap::default(),
            positions: FxHashMap::default(),
        }
    }

    fn order(&mut self, order_id: OrderId) -> Option<ProjectedOrder> {
        if let Some(order) = self.orders.get(&order_id) {
            return Some(*order);
        }
        let order = self.state.orders.get(&order_id)?;
        let projected = ProjectedOrder {
            user: order.user,
            contract: order.contract,
            side: order.side,
            volume: order.volume,
            filled_volume: order.filled_volume,
            reduce_only: order.reduce_only,
            state: order.state,
            pending_amend: order.pending_amend,
            engine_sequence: order.engine_sequence,
        };
        self.orders.insert(order_id, projected);
        Some(projected)
    }

    fn current_sequence_order(&self, target: TargetId, sequence: u64) -> Option<OrderId> {
        if let Some(slot) = self.sequence_orders.get(&(target, sequence)) {
            *slot
        } else {
            self.state.sequence_orders.get(&(target, sequence)).copied()
        }
    }

    fn resolve_sequence(&self, target: TargetId, sequence: u64) -> Option<OrderId> {
        if let Some(order_id) = self.current_sequence_order(target, sequence) {
            return Some(order_id);
        }
        if let Some(slot) = self.bindings.get(&(target, sequence)) {
            return *slot;
        }
        self.state
            .bindings
            .get(&(target, sequence))
            .map(|binding| binding.order_id)
    }

    fn position_size(&mut self, user: UserId, contract: ContractId) -> Fixed {
        let key = (user, contract);
        if let Some(size) = self.positions.get(&key) {
            return *size;
        }
        let size = self
            .state
            .positions
            .get(&key)
            .map_or(Fixed::ZERO, |position| position.size);
        self.positions.insert(key, size);
        size
    }

    /// Mirror the validation-relevant half of `apply_fill_to_order`: the
    /// reduce-only position guard, cumulative filled-volume limit, order
    /// state transition and position size change.
    fn apply_fill(&mut self, order_id: OrderId, volume: Fixed) -> Result<(), DeliveryErrorCode> {
        let snapshot = self
            .order(order_id)
            .ok_or(DeliveryErrorCode::UnknownOrder)?;
        let position = self.position_size(snapshot.user, snapshot.contract);
        if snapshot.reduce_only
            && (position == Fixed::ZERO
                || position.raw().signum() == snapshot.side.sign()
                || volume > position.abs())
        {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        let new_filled = snapshot.filled_volume + volume;
        if new_filled > snapshot.volume {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        if !self.state.contracts.contains_key(&snapshot.contract) {
            return Err(DeliveryErrorCode::UnknownContract);
        }
        let was_terminal = snapshot.state.is_terminal();
        let new_state = if new_filled >= snapshot.volume {
            OrderState::Filled
        } else if was_terminal {
            snapshot.state
        } else {
            OrderState::PartiallyFilled
        };
        if let Some(stored) = self.orders.get_mut(&order_id) {
            stored.filled_volume = new_filled;
            stored.state = new_state;
            if new_state == OrderState::Filled {
                stored.pending_amend = None;
            }
        }
        let signed = Fixed::from_raw(volume.raw() * snapshot.side.sign());
        self.positions
            .insert((snapshot.user, snapshot.contract), position + signed);
        Ok(())
    }

    fn terminate(&mut self, order_id: OrderId, state: OrderState) -> Result<(), DeliveryErrorCode> {
        let order = self
            .order(order_id)
            .ok_or(DeliveryErrorCode::UnknownOrder)?;
        if order.state.is_terminal() {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        if let Some(sequence) = order.engine_sequence {
            let target = self
                .state
                .contracts
                .get(&order.contract)
                .map_or(order.contract as TargetId, |spec| spec.target);
            self.sequence_orders.insert((target, sequence), None);
        }
        if let Some(stored) = self.orders.get_mut(&order_id) {
            stored.state = state;
            stored.pending_amend = None;
        }
        Ok(())
    }

    fn bind(&mut self, order_id: OrderId, sequence: u64) -> Result<(), DeliveryErrorCode> {
        let order = self
            .order(order_id)
            .ok_or(DeliveryErrorCode::UnknownOrder)?;
        if order.state.is_terminal() {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        let target = self
            .state
            .contracts
            .get(&order.contract)
            .map(|spec| spec.target)
            .ok_or(DeliveryErrorCode::UnknownContract)?;
        if let Some(existing) = self.current_sequence_order(target, sequence)
            && existing != order_id
        {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        let previous = order.engine_sequence;
        if let Some(stored) = self.orders.get_mut(&order_id) {
            stored.engine_sequence = Some(sequence);
            if matches!(
                stored.state,
                OrderState::PendingSubmit | OrderState::Unknown
            ) {
                stored.state = OrderState::Open;
            }
        }
        if let Some(previous) = previous
            && previous != sequence
        {
            self.sequence_orders.insert((target, previous), None);
        }
        self.sequence_orders
            .insert((target, sequence), Some(order_id));
        self.record_binding(target, sequence, order_id);
        Ok(())
    }

    fn record_binding(&mut self, target: TargetId, sequence: u64, order_id: OrderId) {
        self.bindings.insert((target, sequence), Some(order_id));
    }

    fn apply_event(
        &mut self,
        target: TargetId,
        event: &DeliveryEvent,
    ) -> Result<(), DeliveryErrorCode> {
        match event.kind {
            DeliveryEventKind::Fill => {
                let taker = self
                    .resolve_sequence(target, event.order_sequence)
                    .ok_or(DeliveryErrorCode::UnknownSequence)?;
                let terminal_contract = self
                    .order(taker)
                    .and_then(|order| self.state.contracts.get(&order.contract))
                    .is_some_and(|spec| spec.status.is_terminal());
                if terminal_contract {
                    return Ok(());
                }
                let maker_sequence = event
                    .counterparty_sequence
                    .ok_or(DeliveryErrorCode::UnknownSequence)?;
                let maker = self
                    .resolve_sequence(target, maker_sequence)
                    .ok_or(DeliveryErrorCode::UnknownSequence)?;
                let taker_order = self.order(taker).ok_or(DeliveryErrorCode::UnknownOrder)?;
                let maker_order = self.order(maker).ok_or(DeliveryErrorCode::UnknownOrder)?;
                if taker_order.side != event.side {
                    return Err(DeliveryErrorCode::InvalidOrder);
                }
                if event.price <= Fixed::ZERO
                    || event.volume <= Fixed::ZERO
                    || event.volume > taker_order.open_volume()
                    || event.volume > maker_order.open_volume()
                {
                    return Err(DeliveryErrorCode::InvalidOrder);
                }
                // Apply taker then maker exactly as the real apply pass does,
                // so cumulative in-page fills and shared positions are checked
                // against the state each fill will actually see.
                self.apply_fill(taker, event.volume)?;
                self.apply_fill(maker, event.volume)?;
            }
            DeliveryEventKind::Rested => {
                if let Some(order_id) = self.resolve_sequence(target, event.order_sequence)
                    && let Some(order) = self.order(order_id)
                    && !order.state.is_terminal()
                    && order.filled_volume == Fixed::ZERO
                    && let Some(stored) = self.orders.get_mut(&order_id)
                {
                    stored.state = OrderState::Open;
                }
            }
            DeliveryEventKind::Cancelled | DeliveryEventKind::Expired => {
                if let Some(order_id) = self.resolve_sequence(target, event.order_sequence)
                    && let Some(order) = self.order(order_id)
                    && !order.state.is_terminal()
                {
                    let state = match event.kind {
                        DeliveryEventKind::Cancelled => OrderState::Cancelled,
                        _ => OrderState::Expired,
                    };
                    self.terminate(order_id, state)?;
                }
            }
            DeliveryEventKind::Rejected => {
                if let Some(order_id) = self.resolve_sequence(target, event.order_sequence)
                    && let Some(order) = self.order(order_id)
                    && !order.state.is_terminal()
                    && matches!(order.state, OrderState::PendingSubmit | OrderState::Unknown)
                {
                    self.terminate(order_id, OrderState::Rejected)?;
                }
            }
            DeliveryEventKind::Triggered => {}
            DeliveryEventKind::Amended => {
                let previous_sequence = event.previous_sequence.unwrap_or(event.order_sequence);
                let order_id = self
                    .resolve_sequence(target, previous_sequence)
                    .or_else(|| self.resolve_sequence(target, event.order_sequence));
                let Some(order_id) = order_id else {
                    return Ok(());
                };
                let Some(order) = self.order(order_id) else {
                    return Ok(());
                };
                if !order.state.is_terminal() {
                    if let Some(pending) = order.pending_amend
                        && pending.new_price == event.price
                        && pending.new_volume == event.volume
                    {
                        let volume_raw = order
                            .filled_volume
                            .raw()
                            .checked_add(pending.new_volume.raw())
                            .ok_or(DeliveryErrorCode::InvalidOrder)?;
                        if let Some(stored) = self.orders.get_mut(&order_id) {
                            stored.volume = Fixed::from_raw(volume_raw);
                            stored.pending_amend = None;
                        }
                    }
                    let current = self
                        .order(order_id)
                        .ok_or(DeliveryErrorCode::UnknownOrder)?;
                    if event.order_sequence != previous_sequence
                        && current.engine_sequence != Some(event.order_sequence)
                    {
                        self.bind(order_id, event.order_sequence)?;
                    }
                } else {
                    // The dispatcher may have settled a cancel from the engine
                    // response before the ingestor consumed an accepted amend.
                    // Keep the terminal order closed, but restore the amended
                    // terms so later fills in this page use the new volume.
                    let volume_raw = order
                        .filled_volume
                        .raw()
                        .checked_add(event.volume.raw())
                        .ok_or(DeliveryErrorCode::InvalidOrder)?;
                    if let Some(stored) = self.orders.get_mut(&order_id) {
                        stored.volume = Fixed::from_raw(volume_raw);
                        stored.pending_amend = None;
                    }
                    if event.order_sequence != previous_sequence {
                        self.record_binding(target, event.order_sequence, order_id);
                    }
                }
            }
        }
        Ok(())
    }
}

/// Undo state for one placement command inside a placement-only batch. The
/// batch applies each command normally, then restores every captured row if
/// any item rejects so no reservation or submit outbox record can escape.
struct DeliveryPlacementUndo {
    order_id: OrderId,
    hold_id: HoldId,
    accounts: Vec<(AccountKey, Option<Buckets>)>,
    hold: Option<Hold>,
    order: Option<OrderIntent>,
    order_created: (u64, OrderId),
    order_created_present: bool,
    client_keys_key: (UserId, ClientKey),
    client_key: Option<OrderId>,
    client_order_ids: Vec<(OrderId, Option<String>)>,
    reduce_key: (UserId, ContractId, OrderSide),
    reduce_reserved: Option<Fixed>,
    outbox_key: (OrderId, OutboxKind),
    outbox: Option<OutboxRecord>,
    outbox_lease: Option<OutboxLease>,
    outbox_seq: u64,
}

impl DeliveryState {
    fn is_placement_command(command: &DeliveryCommand) -> bool {
        matches!(
            command,
            DeliveryCommand::PlaceDeliveryIntent { .. }
                | DeliveryCommand::PlaceDeliveryIntentWithClientOrderId { .. }
        )
    }

    fn placement_undo(&self, command: &DeliveryCommand) -> Option<DeliveryPlacementUndo> {
        let (order_id, client_key, user, contract, side, hold_id) = match command {
            DeliveryCommand::PlaceDeliveryIntent {
                order_id,
                client_key,
                user,
                contract,
                side,
                hold_id,
                ..
            }
            | DeliveryCommand::PlaceDeliveryIntentWithClientOrderId {
                order_id,
                client_key,
                user,
                contract,
                side,
                hold_id,
                ..
            } => (*order_id, *client_key, *user, *contract, *side, *hold_id),
            _ => return None,
        };
        let mut accounts = Vec::new();
        if let Some(asset) = self.contracts.get(&contract).map(|spec| spec.base_asset) {
            for bucket in [Bucket::Available, Bucket::Held] {
                let key = AccountKey::user(user, asset, bucket);
                accounts.push((key, self.accounts.get(&key).copied()));
            }
        }
        let client_keys_key = (user, client_key);
        let existing_id = self.client_keys.get(&client_keys_key).copied();
        let mut client_order_ids = vec![(order_id, self.client_order_ids.get(&order_id).cloned())];
        if let Some(existing_id) = existing_id
            && existing_id != order_id
        {
            client_order_ids.push((
                existing_id,
                self.client_order_ids.get(&existing_id).cloned(),
            ));
        }
        let outbox_key = (order_id, OutboxKind::Submit);
        let reduce_key = (user, contract, side);
        // `apply` increments the sequence before applying each command, so the
        // placement being rolled back will be indexed under the next sequence.
        let next_seq = self.seq.saturating_add(1);
        Some(DeliveryPlacementUndo {
            order_id,
            hold_id,
            accounts,
            hold: self.holds.get(&hold_id).copied(),
            order: self.orders.get(&order_id).copied(),
            order_created: (next_seq, order_id),
            order_created_present: self.order_created.contains(&(next_seq, order_id)),
            client_keys_key,
            client_key: existing_id,
            client_order_ids,
            reduce_key,
            reduce_reserved: self.reduce_reserved.get(&reduce_key).copied(),
            outbox_key,
            outbox: self.outbox.get(&outbox_key).copied(),
            outbox_lease: self.outbox_leases.get(&outbox_key).copied(),
            outbox_seq: self.outbox_seq,
        })
    }

    fn rollback_placement(&mut self, undo: DeliveryPlacementUndo) {
        let (order_id, kind) = undo.outbox_key;
        if let Some(current) = self.outbox.remove(&undo.outbox_key) {
            self.index_outbox_record(order_id, kind, current.seq, OutboxState::Done);
        }
        self.outbox_leases.remove(&undo.outbox_key);
        if let Some(previous) = undo.outbox {
            self.outbox.insert(undo.outbox_key, previous);
            self.index_outbox_record(order_id, kind, previous.seq, previous.state);
        }
        if let Some(lease) = undo.outbox_lease {
            self.outbox_leases.insert(undo.outbox_key, lease);
        }
        self.outbox_seq = undo.outbox_seq;

        match undo.order {
            Some(order) => {
                self.orders.insert(undo.order_id, order);
            }
            None => {
                self.orders.remove(&undo.order_id);
            }
        }
        if undo.order_created_present {
            self.order_created.insert(undo.order_created);
        } else {
            self.order_created.remove(&undo.order_created);
        }
        match undo.client_key {
            Some(previous) => {
                self.client_keys.insert(undo.client_keys_key, previous);
            }
            None => {
                self.client_keys.remove(&undo.client_keys_key);
            }
        }
        for (order_id, previous) in undo.client_order_ids {
            match previous {
                Some(value) => {
                    self.client_order_ids.insert(order_id, value);
                }
                None => {
                    self.client_order_ids.remove(&order_id);
                }
            }
        }
        match undo.reduce_reserved {
            Some(value) => {
                self.reduce_reserved.insert(undo.reduce_key, value);
            }
            None => {
                self.reduce_reserved.remove(&undo.reduce_key);
            }
        }
        match undo.hold {
            Some(hold) => {
                self.holds.insert(undo.hold_id, hold);
            }
            None => {
                self.holds.remove(&undo.hold_id);
            }
        }
        for (key, previous) in undo.accounts {
            match previous {
                Some(buckets) => {
                    self.accounts.insert(key, buckets);
                }
                None => {
                    self.accounts.remove(&key);
                }
            }
        }
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn stats(&self) -> DeliveryStats {
        DeliveryStats {
            accounts: self.accounts.len() as u64,
            holds: self.holds.len() as u64,
            contracts: self.contracts.len() as u64,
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
            settlement_records: self.settlement_records.len() as u64,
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

    pub fn hold_remaining(&self, hold_id: crate::types::HoldId) -> Option<Fixed> {
        self.holds.get(&hold_id).map(|hold| hold.remaining)
    }

    pub fn contract(&self, contract: ContractId) -> Option<ContractSpec> {
        self.contracts.get(&contract).cloned()
    }

    pub fn position_view(&self, user: UserId, contract: ContractId) -> Option<PositionView> {
        let position = self.positions.get(&(user, contract)).copied()?;
        Some(PositionView {
            position,
            mark: self.mark_checkpoint.get(&contract).copied(),
        })
    }

    pub fn positions_view(&self, user: UserId) -> Vec<PositionView> {
        self.user_positions
            .range((user, ContractId::MIN)..=(user, ContractId::MAX))
            .filter_map(|(_, contract)| {
                self.positions
                    .get(&(user, *contract))
                    .map(|position| PositionView {
                        position: *position,
                        mark: self.mark_checkpoint.get(contract).copied(),
                    })
            })
            .collect()
    }

    /// Bounded page of positions ordered by `(user, contract)` for the
    /// read-only status console, driven by the derived user index.
    pub fn positions_page(&self, limit: usize) -> Vec<PositionView> {
        self.user_positions
            .iter()
            .take(limit)
            .filter_map(|(user, contract)| {
                self.positions
                    .get(&(*user, *contract))
                    .map(|position| PositionView {
                        position: *position,
                        mark: self.mark_checkpoint.get(contract).copied(),
                    })
            })
            .collect()
    }

    /// Global newest-first order page for the read-only status console,
    /// bounded by the derived `(created_seq, order_id)` index.
    pub fn orders_page(&self, limit: usize) -> Vec<OrderView> {
        self.order_created
            .iter()
            .rev()
            .take(limit)
            .filter_map(|(_, order_id)| self.order_view(*order_id))
            .collect()
    }

    /// Non-terminal orders for one contract in deterministic creation order.
    /// The expiry driver uses this page to cancel or force-expire working
    /// orders before settlement.
    pub fn open_orders_by_contract(&self, contract: ContractId, limit: usize) -> Vec<OrderView> {
        let mut rows: Vec<(u64, OrderId)> = self
            .orders
            .values()
            .filter(|order| order.contract == contract && !order.state.is_terminal())
            .map(|order| (order.created_seq, order.id))
            .collect();
        rows.sort_unstable();
        rows.truncate(limit.clamp(1, 4_096));
        rows.into_iter()
            .filter_map(|(_, order_id)| self.order_view(order_id))
            .collect()
    }

    /// Newest-first retained order history for one user, strictly before
    /// `before_seq` (pass `u64::MAX` for the first page). Filters the retained
    /// order map so history works across restarts and snapshot retention
    /// without a second derived index.
    pub fn orders_for_user_before(
        &self,
        user: UserId,
        before_seq: u64,
        limit: usize,
    ) -> Vec<OrderView> {
        let mut rows: Vec<&OrderIntent> = self
            .orders
            .values()
            .filter(|order| order.user == user && order.created_seq < before_seq)
            .collect();
        rows.sort_by(|left, right| {
            right
                .created_seq
                .cmp(&left.created_seq)
                .then_with(|| right.id.cmp(&left.id))
        });
        rows.truncate(limit.clamp(1, 1_000));
        rows.into_iter()
            .filter_map(|order| self.order_view(order.id))
            .collect()
    }

    /// All configured contracts, ordered by id.
    pub fn contracts_view(&self) -> Vec<ContractSpec> {
        let mut rows: Vec<ContractSpec> = self.contracts.values().cloned().collect();
        rows.sort_by_key(|spec| spec.contract_id);
        rows
    }

    /// Collateral rows for the read-only status console. Internal owners are
    /// included so a reconciliation view shows fees, clearing and insurance.
    pub fn accounts_page(&self, limit: usize) -> Vec<AccountRow> {
        let mut rows: Vec<AccountRow> = self
            .accounts
            .keys()
            .filter(|key| key.bucket == Bucket::Available)
            .map(|key| AccountRow {
                owner: key.owner,
                asset: key.asset,
                available: self
                    .accounts
                    .get(key)
                    .map_or(Fixed::ZERO, |row| row.available),
                held: self
                    .accounts
                    .get(&AccountKey {
                        bucket: Bucket::Held,
                        ..*key
                    })
                    .map_or(Fixed::ZERO, |row| row.held),
            })
            .collect();
        rows.sort_by_key(|row| (row.asset, row.owner));
        rows.truncate(limit);
        rows
    }

    pub fn mark_view(&self, contract: ContractId) -> Option<MarkPoint> {
        self.mark_checkpoint.get(&contract).copied()
    }

    pub fn settlement_view(&self, contract: ContractId) -> Option<DeliverySettlement> {
        self.settlements.get(&contract).cloned()
    }

    pub fn settlement_records_view(
        &self,
        contract: ContractId,
        limit: usize,
    ) -> Vec<DeliverySettlementRecord> {
        let mut rows: Vec<DeliverySettlementRecord> = self
            .settlement_records
            .values()
            .filter(|record| record.contract == contract)
            .cloned()
            .collect();
        rows.sort_by_key(|record| record.user);
        rows.truncate(limit.clamp(1, 4096));
        rows
    }

    pub fn insurance_view(&self, pool: u32) -> Option<InsuranceFund> {
        self.insurance_pools.get(&pool).copied()
    }

    pub fn contract_risk(&self, contract: ContractId) -> Option<crate::types::ContractRiskView> {
        let spec = self.contracts.get(&contract)?;
        Some(crate::types::ContractRiskView {
            contract,
            mark: self.mark_checkpoint.get(&contract).copied(),
            status: spec.status,
            settlement_price: self.settlements.get(&contract).map(|s| s.settlement_price),
            insurance: self.insurance_pools.get(&spec.insurance_pool).copied(),
            open_interest: self
                .open_interest
                .get(&contract)
                .copied()
                .unwrap_or(Fixed::ZERO),
            positions: self.position_counts.get(&contract).copied().unwrap_or(0),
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
            client_order_id: self.client_order_ids.get(&order_id).cloned(),
        })
    }

    /// Preview one `WaitOrders` predicate without cloning a still-pending
    /// view. Returns the view only once the requested completion predicate is
    /// satisfied.
    pub fn wait_order_view(&self, wait: &crate::types::WaitOrder) -> Option<OrderView> {
        let order = *self.orders.get(&wait.order_id)?;
        let submit = self
            .outbox
            .get(&(wait.order_id, OutboxKind::Submit))
            .map_or(OutboxState::Pending, |record| record.state);
        let cancel = self
            .outbox
            .get(&(wait.order_id, OutboxKind::Cancel))
            .map(|record| record.state);
        let amend = self
            .outbox
            .get(&(wait.order_id, OutboxKind::Amend))
            .map(|record| record.state);
        let settled = match wait.kind {
            OutboxKind::Submit => order.state.is_terminal() || order.engine_sequence.is_some(),
            OutboxKind::Cancel => {
                order.state.is_terminal()
                    || (!order.cancel_pending && cancel != Some(OutboxState::Pending))
            }
            OutboxKind::Amend => {
                order.state.is_terminal()
                    || order.pending_amend.is_none()
                    || amend == Some(OutboxState::Dead)
            }
        };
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

    pub fn order_by_sequence(&self, target: TargetId, sequence: u64) -> Option<OrderView> {
        let order_id = *self.sequence_orders.get(&(target, sequence))?;
        self.order_view(order_id)
    }

    /// Exact order lookup by the deterministic client key.
    pub fn order_by_client_key(&self, user: UserId, client_key: ClientKey) -> Option<OrderView> {
        let order_id = *self.client_keys.get(&(user, client_key))?;
        self.order_view(order_id)
    }

    /// Resolves an engine sequence to its ledger order, including sequences
    /// superseded by an amend or cleared when the dispatcher settled a
    /// terminal engine response ahead of the ingestor.
    ///
    /// `sequence_orders` is the order's current identity. The replicated
    /// binding log keeps earlier sequences for the target, so an event that
    /// was ordered before the amend (or cancel) can still be applied when the
    /// dispatcher learned the new sequence first. Public sequence reads stay
    /// current-only; this lookup is for ordered event ingestion.
    fn resolve_sequence(&self, target: TargetId, sequence: u64) -> Option<OrderId> {
        self.sequence_orders
            .get(&(target, sequence))
            .copied()
            .or_else(|| {
                self.bindings
                    .get(&(target, sequence))
                    .map(|binding| binding.order_id)
            })
    }

    pub fn conditional(&self, order_id: OrderId) -> Option<ConditionalOrder> {
        self.conditionals.get(&order_id).cloned()
    }

    /// Bounded newest-first conditionals for one user, backed by the derived
    /// `(created_seq, id)` index. The index is rebuilt on snapshot load and
    /// pruned with the terminal-conditional window, so the read never scans
    /// the global conditional map.
    pub fn conditionals(&self, user: UserId, limit: usize) -> Vec<ConditionalOrder> {
        let Some(ids) = self.user_conditionals.get(&user) else {
            return Vec::new();
        };
        ids.iter()
            .rev()
            .take(limit.clamp(1, 256))
            .filter_map(|(_, order_id)| self.conditionals.get(order_id).cloned())
            .collect()
    }

    /// Bounded newest-first bridge transfers for one user.
    pub fn bridge_transfers_for_user(&self, user: UserId, limit: usize) -> Vec<BridgeTransfer> {
        let Some(ids) = self.user_bridge_transfers.get(&user) else {
            return Vec::new();
        };
        ids.iter()
            .rev()
            .take(limit.clamp(1, 4096))
            .filter_map(|(_, transfer_id)| self.bridge_transfers.get(transfer_id).cloned())
            .collect()
    }

    pub fn decision(&self, decision_id: DecisionId) -> Option<DecisionRecord> {
        self.decisions.get(&decision_id).cloned()
    }

    /// Bounded page of pending conditionals whose trigger is crossed by
    /// `mark`. The four ranges are the ordered-index scan described in the
    /// design; the trigger service never scans every conditional order.
    pub fn triggerable(
        &self,
        contract: ContractId,
        mark: Fixed,
        cursor: Option<OrderId>,
        limit: usize,
    ) -> Vec<ConditionalOrder> {
        if mark <= Fixed::ZERO {
            return Vec::new();
        }
        let Some(index) = self.conditional_index.get(&contract) else {
            return Vec::new();
        };
        let cap = limit.clamp(1, 4096);
        let min = Fixed::from_raw(i128::MIN);
        let max = Fixed::from_raw(i128::MAX);
        let ranges = |kind: TriggerKind, side: OrderSide| {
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
            start..=end
        };
        // Common case: collect and return the exact order-id-sorted page. If a
        // mark move crosses more than the bounded scan allowance, fall back to
        // a lazy trigger-key-ordered page so one read never walks a huge
        // crossed range under the state lock.
        let soft_limit = cap.saturating_mul(4).max(512);
        let mut ids = Vec::new();
        let mut bounded_fallback = false;
        'collect: for kind in [TriggerKind::TakeProfit, TriggerKind::StopLoss] {
            for side in [OrderSide::Buy, OrderSide::Sell] {
                for key in index.range(ranges(kind, side)) {
                    ids.push(key.order_id);
                    if ids.len() > soft_limit {
                        bounded_fallback = true;
                        break 'collect;
                    }
                }
            }
        }
        if bounded_fallback {
            let mut rows = Vec::with_capacity(cap.min(256));
            'page: for kind in [TriggerKind::TakeProfit, TriggerKind::StopLoss] {
                for side in [OrderSide::Buy, OrderSide::Sell] {
                    for key in index.range(ranges(kind, side)) {
                        if cursor.is_some_and(|cursor| key.order_id <= cursor) {
                            continue;
                        }
                        if let Some(conditional) = self.conditionals.get(&key.order_id) {
                            rows.push(conditional.clone());
                            if rows.len() >= cap {
                                break 'page;
                            }
                        }
                    }
                }
            }
            return rows;
        }
        ids.sort_unstable();
        ids.dedup();
        if let Some(cursor) = cursor {
            ids.retain(|order_id| *order_id > cursor);
        }
        ids.truncate(cap);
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
    /// The retained log is ordered by its strictly increasing `seq`, so this
    /// seeks by binary search and returns only the requested page instead of
    /// walking history on every router refresh.
    pub fn bindings_since(&self, after_seq: u64, limit: usize) -> Vec<RouterBinding> {
        let mut low = 0usize;
        let mut high = self.binding_log.len();
        while low < high {
            let mid = low + (high - low) / 2;
            if self.binding_log[mid].seq <= after_seq {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        self.binding_log
            .iter()
            .skip(low)
            .take(limit.clamp(1, 8192))
            .copied()
            .collect()
    }

    /// Highest binding sequence that has been evicted from the retained log.
    /// The router uses it to prune its local sequence→cell map. An empty log
    /// means every sequence up to `router_seq` is gone (or none ever existed).
    pub fn binding_watermark(&self) -> u64 {
        self.binding_log
            .front()
            .map_or(self.router_seq, |binding| binding.seq.saturating_sub(1))
    }

    /// One retained binding page plus the current replicated watermark, so a
    /// router refresh needs one read instead of a page read plus a watermark
    /// read per cell.
    pub fn binding_page(&self, after_seq: u64, limit: usize) -> BindingPage {
        BindingPage {
            watermark: self.binding_watermark(),
            bindings: self.bindings_since(after_seq, limit),
        }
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
        let limit = limit.clamp(1, 4096);
        let fetch = |transfer_id: &TransferId| self.bridge_transfers.get(transfer_id).cloned();
        match state {
            Some(BridgeState::Complete) => self
                .bridge_complete
                .iter()
                .take(limit)
                .filter_map(|(_, transfer_id)| fetch(transfer_id))
                .collect(),
            Some(BridgeState::Failed) => self
                .bridge_failed
                .iter()
                .take(limit)
                .filter_map(|(_, transfer_id)| fetch(transfer_id))
                .collect(),
            Some(BridgeState::Pending) => self
                .bridge_pending
                .iter()
                .filter_map(|(_, transfer_id)| fetch(transfer_id))
                .filter(|transfer| transfer.state == BridgeState::Pending)
                .take(limit)
                .collect(),
            None => {
                // Merge the three creation-time-ordered indexes without
                // scanning the retained terminal history.
                let mut pending = self.bridge_pending.iter().peekable();
                let mut complete = self.bridge_complete.iter().peekable();
                let mut failed = self.bridge_failed.iter().peekable();
                let mut rows = Vec::with_capacity(limit.min(256));
                while rows.len() < limit {
                    let next = [
                        pending.peek().copied(),
                        complete.peek().copied(),
                        failed.peek().copied(),
                    ]
                    .into_iter()
                    .flatten()
                    .min();
                    let Some(key) = next else {
                        break;
                    };
                    if pending.peek().is_some_and(|candidate| **candidate == *key) {
                        pending.next();
                    } else if complete.peek().is_some_and(|candidate| **candidate == *key) {
                        complete.next();
                    } else {
                        failed.next();
                    }
                    if let Some(transfer) = fetch(&key.1) {
                        rows.push(transfer);
                    }
                }
                rows
            }
            Some(_) => {
                let mut transfers: Vec<_> = self
                    .bridge_transfers
                    .values()
                    .filter(|transfer| transfer.state == state.expect("matched Some"))
                    .cloned()
                    .collect();
                transfers.sort_by_key(|transfer| (transfer.created_ms, transfer.transfer_id));
                transfers.truncate(limit);
                transfers
            }
        }
    }

    /// One coherent per-user view for the BFF poll path. Called under one
    /// state lock so account, positions, conditionals and transfers all come
    /// from the same applied sequence.
    pub fn user_state_view(
        &self,
        user: UserId,
        asset: AssetId,
        contract: ContractId,
        conditional_limit: usize,
        transfer_limit: usize,
    ) -> crate::types::UserStateView {
        let account = self.account_view(user, asset);
        let positions = self.positions_view(user);
        let conditionals = self
            .conditionals(user, conditional_limit)
            .into_iter()
            .map(crate::types::ConditionalOrderView::from)
            .collect();
        let transfers = self
            .bridge_transfers_for_user(user, transfer_limit)
            .iter()
            .map(crate::types::BridgeTransferView::from)
            .collect();
        let (mark, contract_risk, account_risk) = if contract != 0 {
            (
                self.mark_view(contract),
                self.contract_risk(contract),
                self.position_risk(user, contract, Fixed::ZERO),
            )
        } else {
            (None, None, None)
        };
        crate::types::UserStateView {
            user,
            asset,
            contract,
            account,
            positions,
            conditionals,
            transfers,
            mark,
            contract_risk,
            account_risk,
            seq: self.seq,
        }
    }

    pub fn bridge_stats(&self) -> BridgeStats {
        let pending = self.bridge_pending.len() as u64;
        let complete = self.bridge_complete.len() as u64;
        let failed = self.bridge_failed.len() as u64;
        let mut pending_amount = Fixed::ZERO;
        for (_, transfer_id) in &self.bridge_pending {
            if let Some(transfer) = self.bridge_transfers.get(transfer_id) {
                pending_amount += transfer.amount;
            }
        }
        BridgeStats {
            total: self.bridge_transfers.len() as u64,
            pending,
            complete,
            failed,
            pending_amount,
            oldest_pending_ms: self
                .bridge_pending
                .first()
                .map(|(created_ms, _)| *created_ms),
        }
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

    /// Missing backing data is treated as healthy so a pure delivery-ledger test or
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
        self.pending_outbox_page(None, false, limit, &[])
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
        self.pending_outbox_page(Some((worker, now_ms)), false, limit, targets)
    }

    /// Read-only preview for `AwaitPending`: active leases are exclusive for
    /// every worker, including the caller, so an idle wait does not spin on
    /// the dispatcher's own in-flight claim until the lease expires or the
    /// record settles.
    pub fn claimable_outbox_for_wait(
        &self,
        worker: u64,
        now_ms: u64,
        limit: usize,
        targets: &[TargetId],
    ) -> Vec<OutboxRecord> {
        self.pending_outbox_page(Some((worker, now_ms)), true, limit, targets)
    }

    /// One bounded page from the per-target pending index. The old path
    /// collected and sorted every outbox record; the index only visits
    /// pending records and stops after `limit` per target before the final
    /// global sequence sort.
    fn pending_outbox_page(
        &self,
        claim: Option<(u64, u64)>,
        exclusive_leases: bool,
        limit: usize,
        targets: &[TargetId],
    ) -> Vec<OutboxRecord> {
        let limit = limit.clamp(1, 4096);
        let mut target_ids: Vec<TargetId> = if targets.is_empty() {
            self.outbox_pending.keys().copied().collect()
        } else {
            targets.to_vec()
        };
        target_ids.sort_unstable();
        target_ids.dedup();
        let mut records = Vec::with_capacity(limit);
        for target in target_ids {
            let Some(pending) = self.outbox_pending.get(&target) else {
                continue;
            };
            let mut taken = 0usize;
            for (_, order_id, kind) in pending {
                let Some(record) = self.outbox.get(&(*order_id, *kind)) else {
                    continue;
                };
                if record.state != OutboxState::Pending {
                    continue;
                }
                if let Some((worker, now_ms)) = claim
                    && !self.record_claimable(record, worker, now_ms, exclusive_leases, targets)
                {
                    continue;
                }
                records.push(*record);
                taken += 1;
                if taken >= limit {
                    break;
                }
            }
        }
        records.sort_unstable_by_key(|record| (record.seq, record.order_id, record.kind));
        records.truncate(limit);
        records
    }

    fn outbox_target(&self, order_id: OrderId) -> Option<TargetId> {
        let order = self.orders.get(&order_id)?;
        self.contracts.get(&order.contract).map(|spec| spec.target)
    }

    fn index_outbox_record(
        &mut self,
        order_id: OrderId,
        kind: OutboxKind,
        seq: u64,
        state: OutboxState,
    ) {
        let Some(target) = self.outbox_target(order_id) else {
            return;
        };
        let key = (seq, order_id, kind);
        if state == OutboxState::Pending {
            self.outbox_pending.entry(target).or_default().insert(key);
        } else if let Some(pending) = self.outbox_pending.get_mut(&target) {
            pending.remove(&key);
            if pending.is_empty() {
                self.outbox_pending.remove(&target);
            }
        }
    }

    fn record_claimable(
        &self,
        record: &OutboxRecord,
        worker: u64,
        now_ms: u64,
        exclusive_leases: bool,
        targets: &[TargetId],
    ) -> bool {
        record.state == OutboxState::Pending
            && (targets.is_empty()
                || self.orders.get(&record.order_id).is_some_and(|order| {
                    self.contracts
                        .get(&order.contract)
                        .is_some_and(|spec| targets.contains(&spec.target))
                }))
            && self
                .outbox_leases
                .get(&(record.order_id, record.kind))
                .is_none_or(|lease| {
                    lease.expires_at_ms <= now_ms || (!exclusive_leases && lease.owner == worker)
                })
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
        let records = self.pending_outbox_page(Some((worker, now_ms)), false, limit, targets);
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

    pub fn apply(&mut self, command: &DeliveryCommand) -> DeliveryResponse {
        if let DeliveryCommand::Batch { commands } = command {
            if !commands.is_empty() && commands.iter().all(Self::is_placement_command) {
                let mut undos = Vec::with_capacity(commands.len());
                let mut batch = Vec::with_capacity(commands.len());
                let mut rejected = false;
                for command in commands {
                    let undo = self
                        .placement_undo(command)
                        .expect("placement batch commands checked above");
                    let response = self.apply(command);
                    if matches!(response.outcome, DeliveryOutcome::Rejected { .. }) {
                        rejected = true;
                    }
                    undos.push(undo);
                    batch.push(response);
                }
                if rejected {
                    for undo in undos.into_iter().rev() {
                        self.rollback_placement(undo);
                    }
                }
                return DeliveryResponse {
                    seq: self.seq,
                    outcome: DeliveryOutcome::Batch {
                        applied: batch.len() as u32,
                    },
                    records: Vec::new(),
                    batch,
                };
            }
            let batch: Vec<DeliveryResponse> =
                commands.iter().map(|command| self.apply(command)).collect();
            return DeliveryResponse {
                seq: self.seq,
                outcome: DeliveryOutcome::Batch {
                    applied: batch.len() as u32,
                },
                records: Vec::new(),
                batch,
            };
        }

        self.seq = self.seq.saturating_add(1);
        let seq = self.seq;

        if let DeliveryCommand::ClaimOutbox {
            worker,
            now_ms,
            lease_ms,
            limit,
            targets,
        } = command
        {
            let records = self.claim_outbox(*worker, *now_ms, *lease_ms, *limit as usize, targets);
            return DeliveryResponse {
                seq,
                outcome: DeliveryOutcome::OutboxClaimed,
                records,
                batch: Vec::new(),
            };
        }

        match self.apply_inner(command, seq) {
            Ok(outcome) => DeliveryResponse {
                seq,
                outcome,
                records: Vec::new(),
                batch: Vec::new(),
            },
            Err(code) => DeliveryResponse {
                seq,
                outcome: DeliveryOutcome::Rejected { code },
                records: Vec::new(),
                batch: Vec::new(),
            },
        }
    }

    fn apply_inner(
        &mut self,
        command: &DeliveryCommand,
        seq: u64,
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        match command {
            DeliveryCommand::Noop => Ok(DeliveryOutcome::Empty),
            DeliveryCommand::ConfigureContract { spec } => self.configure_contract(spec),
            DeliveryCommand::UpdateContractSpec {
                contract,
                contract_type,
                display_alias,
            } => self.update_contract_spec(*contract, *contract_type, display_alias),
            DeliveryCommand::AdminCloseContract {
                contract,
                settlement_price,
                now_ms,
                reason,
            } => self.admin_close_contract(*contract, *settlement_price, *now_ms, reason, seq),
            DeliveryCommand::CreditCollateral {
                transfer_id,
                user,
                asset,
                amount,
            } => self.transfer(*transfer_id, *user, *asset, *amount, true),
            DeliveryCommand::DebitCollateral {
                transfer_id,
                user,
                asset,
                amount,
            } => self.transfer(*transfer_id, *user, *asset, *amount, false),
            DeliveryCommand::PlaceDeliveryIntent {
                order_id,
                client_key,
                user,
                contract,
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
                *contract,
                *side,
                *price,
                *volume,
                *leverage,
                *reduce_only,
                *hold_id,
                *hold_amount,
                *engine_order,
                None,
                seq,
            ),
            DeliveryCommand::PlaceDeliveryIntentWithClientOrderId {
                order_id,
                client_key,
                user,
                contract,
                side,
                price,
                volume,
                leverage,
                reduce_only,
                hold_id,
                hold_amount,
                client_order_id,
                engine_order,
            } => self.place_intent(
                *order_id,
                *client_key,
                *user,
                *contract,
                *side,
                *price,
                *volume,
                *leverage,
                *reduce_only,
                *hold_id,
                *hold_amount,
                *engine_order,
                Some(client_order_id.as_str()),
                seq,
            ),
            DeliveryCommand::CancelDeliveryIntent { order_id } => {
                self.cancel_intent(*order_id, seq)
            }
            DeliveryCommand::AmendDeliveryIntent {
                order_id,
                new_price,
                new_volume,
                new_hold_amount,
            } => self.amend_intent(*order_id, *new_price, *new_volume, *new_hold_amount, seq),
            DeliveryCommand::PlaceDeliveryConditional {
                order_id,
                client_key,
                user,
                contract,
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
                *contract,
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
            DeliveryCommand::CancelDeliveryConditional { order_id } => {
                self.cancel_conditional(*order_id, seq)
            }
            DeliveryCommand::TriggerDeliveryConditional {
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
            DeliveryCommand::SetTargetStatus {
                target,
                close_only,
                reason,
            } => self.set_target_status(*target, *close_only, reason, seq),
            DeliveryCommand::ApplyDeliveryPostings {
                target,
                engine_id,
                cursor,
                postings,
            } => self.apply_postings(*target, *engine_id, *cursor, postings, seq),
            DeliveryCommand::BindDeliveryOrder {
                order_id,
                engine_id,
                engine_sequence,
                cell,
            } => self.bind_order(*order_id, *engine_id, *engine_sequence, *cell, seq),
            DeliveryCommand::RejectDeliveryOrder { order_id } => {
                self.terminate_order(*order_id, OrderState::Rejected, seq)
            }
            DeliveryCommand::ConfirmAmend { order_id } => self.confirm_amend(*order_id, seq),
            DeliveryCommand::RejectAmend { order_id } => self.reject_amend(*order_id, seq),
            DeliveryCommand::AckAmendDispatch { order_id } => {
                self.ack_amend_dispatch(*order_id, seq)
            }
            DeliveryCommand::CancelDeliveryOrder { order_id } => {
                self.terminate_order(*order_id, OrderState::Cancelled, seq)
            }
            DeliveryCommand::ExpireDeliveryOrder { order_id } => {
                self.terminate_order(*order_id, OrderState::Expired, seq)
            }
            DeliveryCommand::ApplyDeliveryEvents {
                target,
                engine_id,
                events,
            } => self.apply_events(*target, *engine_id, events, seq),
            DeliveryCommand::BeginBridgeTransfer {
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
            DeliveryCommand::AdvanceBridgeTransfer {
                transfer_id,
                to,
                now_ms,
            } => self.advance_bridge_transfer(*transfer_id, *to, *now_ms, seq),
            DeliveryCommand::FailBridgeTransfer {
                transfer_id,
                reason,
                now_ms,
            } => self.fail_bridge_transfer(*transfer_id, reason, *now_ms, seq),
            DeliveryCommand::SetBridgeBacking {
                asset,
                spot_escrow,
                liability,
                reason,
                now_ms,
            } => self.set_bridge_backing(*asset, *spot_escrow, *liability, reason, *now_ms, seq),
            DeliveryCommand::SetMarkCheckpoint { epoch, marks } => {
                self.set_mark_checkpoint(*epoch, marks, seq)
            }
            DeliveryCommand::SetContractStatus { contract, status } => {
                self.set_contract_status(*contract, *status, seq)
            }
            DeliveryCommand::SettleDeliveryBatch {
                contract,
                epoch,
                settlement_price,
                settlement_ts,
                window_start_ms,
                window_end_ms,
                sample_count,
                evidence,
                max_positions,
            } => self.settle_delivery_batch(
                *contract,
                *epoch,
                *settlement_price,
                *settlement_ts,
                *window_start_ms,
                *window_end_ms,
                *sample_count,
                evidence,
                *max_positions,
                seq,
            ),
            DeliveryCommand::StartLiquidation {
                decision_id,
                user,
                contract,
                position_seq,
                volume,
                mark_epoch,
                mark,
                reason,
                evidence,
            } => self.start_liquidation(
                *decision_id,
                *user,
                *contract,
                *position_seq,
                *volume,
                *mark_epoch,
                *mark,
                reason,
                evidence,
                seq,
            ),
            DeliveryCommand::StartLiquidationAuction {
                decision_id,
                user,
                contract,
                position_seq,
                volume,
                mark_epoch,
                mark,
                reason,
                evidence,
            } => self.start_liquidation_auction(
                *decision_id,
                *user,
                *contract,
                *position_seq,
                *volume,
                *mark_epoch,
                *mark,
                reason,
                evidence,
                seq,
            ),
            DeliveryCommand::FundInsurance {
                transfer_id,
                pool,
                asset,
                amount,
            } => self.fund_insurance(*transfer_id, *pool, *asset, *amount),
            DeliveryCommand::Batch { .. } => unreachable!("batch is handled by apply"),
            DeliveryCommand::ClaimOutbox { .. } => unreachable!("claim is handled by apply"),
        }
    }

    fn configure_contract(
        &mut self,
        spec: &ContractSpec,
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        spec.validate()?;
        if let Some(existing) = self.contracts.get(&spec.contract_id) {
            // Contract rows are append-and-promote: immutable terms must
            // match, while runtime status and display metadata may advance
            // without restarting the ledger. This makes periodic bootstrap
            // reloads idempotent across quarterly alias rollover.
            let mut comparable = existing.clone();
            comparable.status = spec.status;
            comparable.contract_type = spec.contract_type;
            comparable.display_alias = spec.display_alias.clone();
            if comparable != *spec {
                return Err(DeliveryErrorCode::ContractExists);
            }
            if let Some(stored) = self.contracts.get_mut(&spec.contract_id) {
                stored.contract_type = spec.contract_type;
                stored.display_alias = spec.display_alias.clone();
            }
            return Ok(DeliveryOutcome::Configured {
                contract: spec.contract_id,
            });
        }
        if self
            .contracts
            .values()
            .any(|existing| existing.target == spec.target || existing.symbol_id == spec.symbol_id)
        {
            return Err(DeliveryErrorCode::InvalidContract);
        }
        self.contracts.insert(spec.contract_id, spec.clone());
        self.insurance_pools
            .entry(spec.insurance_pool)
            .or_insert(InsuranceFund {
                pool: spec.insurance_pool,
                balance: Fixed::ZERO,
            });
        Ok(DeliveryOutcome::Configured {
            contract: spec.contract_id,
        })
    }

    fn update_contract_spec(
        &mut self,
        contract: ContractId,
        contract_type: DeliveryContractType,
        display_alias: &str,
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        let spec = self
            .contracts
            .get_mut(&contract)
            .ok_or(DeliveryErrorCode::UnknownContract)?;
        spec.contract_type = contract_type;
        spec.display_alias = display_alias.to_string();
        Ok(DeliveryOutcome::ContractUpdated { contract })
    }

    fn has_open_orders(&self, contract: ContractId) -> bool {
        self.orders
            .values()
            .any(|order| order.contract == contract && !order.state.is_terminal())
            || self.conditionals.values().any(|conditional| {
                conditional.contract == contract && conditional.state == ConditionalState::Pending
            })
    }

    fn has_open_positions(&self, contract: ContractId) -> bool {
        self.positions
            .values()
            .any(|position| position.contract == contract && position.is_open())
    }

    fn cancel_pending_conditionals(
        &mut self,
        contract: ContractId,
        seq: u64,
    ) -> Result<u32, DeliveryErrorCode> {
        let mut ids: Vec<OrderId> = self
            .conditionals
            .iter()
            .filter(|(_, conditional)| {
                conditional.contract == contract && conditional.state == ConditionalState::Pending
            })
            .map(|(order_id, _)| *order_id)
            .collect();
        ids.sort_unstable();
        let mut cancelled = 0u32;
        for order_id in ids {
            let mut conditional = self
                .conditionals
                .get(&order_id)
                .cloned()
                .ok_or(DeliveryErrorCode::UnknownConditional)?;
            if conditional.state != ConditionalState::Pending {
                continue;
            }
            if let Some(hold) = self.holds.get(&conditional.hold_id).copied() {
                self.release_hold_amount(conditional.hold_id, hold.remaining)?;
            }
            self.remove_conditional_index(&conditional);
            conditional.state = ConditionalState::Cancelled;
            conditional.updated_seq = seq;
            self.user_conditionals
                .entry(conditional.user)
                .or_default()
                .insert((conditional.created_seq, order_id));
            self.conditionals.insert(order_id, conditional);
            self.record_terminal_conditional(order_id);
            cancelled += 1;
        }
        Ok(cancelled)
    }

    /// Administrative close for chain rotation. Unlike the calendar expiry
    /// path this may run before `expiry_ts`: it atomically expires every
    /// working order and pending conditional (releasing holds), settles every
    /// open position at the supplied price or a fresh replicated mark, releases
    /// isolated margin and tombstones the contract `Delisted`. Idempotent once
    /// terminal. Settlement/shortfall history is retained.
    fn admin_close_contract(
        &mut self,
        contract: ContractId,
        requested_price: Fixed,
        now_ms: u64,
        reason: &str,
        seq: u64,
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        if now_ms == 0 || reason.len() > MAX_DECISION_TEXT {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        let mut spec = self
            .contracts
            .get(&contract)
            .cloned()
            .ok_or(DeliveryErrorCode::UnknownContract)?;
        let existing = self.settlements.get(&contract).cloned();
        let open_positions = self.has_open_positions(contract);
        if spec.status == DeliveryContractStatus::Delisted
            && !self.has_open_orders(contract)
            && !open_positions
        {
            let (price, ts) = match &existing {
                Some(settlement) => (settlement.settlement_price, settlement.settlement_ts),
                None => {
                    let price = if requested_price > Fixed::ZERO {
                        requested_price
                    } else {
                        self.fresh_mark_price(&spec, now_ms)?
                    };
                    (price, now_ms)
                }
            };
            if price <= Fixed::ZERO {
                return Err(DeliveryErrorCode::InvalidSettlementPrice);
            }
            return Ok(DeliveryOutcome::AdminClosed {
                contract,
                orders_expired: 0,
                conditionals_cancelled: 0,
                positions_settled: 0,
                settlement_price: price,
                settlement_ts: ts,
                status: DeliveryContractStatus::Delisted,
                already_closed: true,
            });
        }
        let settlement_price = if let Some(existing) = &existing {
            existing.settlement_price
        } else if requested_price > Fixed::ZERO {
            requested_price
        } else {
            self.fresh_mark_price(&spec, now_ms)?
        };
        if settlement_price <= Fixed::ZERO {
            return Err(DeliveryErrorCode::InvalidSettlementPrice);
        }

        // Expire every working order first; terminate_order releases its
        // hold, retires outbox rows, clears pending amends and updates the
        // reduce-only reservation index.
        let mut order_ids: Vec<OrderId> = self
            .orders
            .values()
            .filter(|order| order.contract == contract && !order.state.is_terminal())
            .map(|order| order.id)
            .collect();
        order_ids.sort_unstable();
        let mut orders_expired = 0u32;
        for order_id in order_ids {
            let still_open = self
                .orders
                .get(&order_id)
                .is_some_and(|order| !order.state.is_terminal());
            if !still_open {
                continue;
            }
            self.terminate_order(order_id, OrderState::Expired, seq)?;
            orders_expired += 1;
        }
        let conditionals_cancelled = self.cancel_pending_conditionals(contract, seq)?;

        let (epoch, settlement_ts) = if let Some(existing) = existing {
            (existing.epoch, existing.settlement_ts)
        } else {
            let ts = now_ms;
            self.settlements.insert(
                contract,
                DeliverySettlement {
                    contract,
                    epoch: 1,
                    settlement_price,
                    settlement_ts: ts,
                    window_start_ms: ts.saturating_sub(spec.settlement_window_ms),
                    window_end_ms: ts.max(1),
                    sample_count: spec.min_settlement_samples.max(1),
                    evidence: reason.to_string(),
                    created_seq: seq,
                },
            );
            spec.status = DeliveryContractStatus::Settling;
            if let Some(current) = self.contracts.get_mut(&contract) {
                current.status = DeliveryContractStatus::Settling;
            }
            (1, ts)
        };

        let mut users: Vec<UserId> = self
            .positions
            .iter()
            .filter(|((_, position_contract), position)| {
                *position_contract == contract && position.is_open()
            })
            .map(|((user, _), _)| *user)
            .collect();
        users.sort_unstable();
        let mut positions_settled = 0u32;
        for user in users {
            let still_open = self
                .positions
                .get(&(user, contract))
                .is_some_and(|position| position.is_open());
            if !still_open {
                continue;
            }
            if self.settlement_records.contains_key(&(contract, user)) {
                return Err(DeliveryErrorCode::InvalidOrder);
            }
            self.settle_delivery_position(contract, user, settlement_price, epoch, seq)?;
            positions_settled += 1;
        }
        self.settlement_cursor.remove(&contract);
        if self.has_open_orders(contract) || self.has_open_positions(contract) {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        let target = spec.target;
        self.target_status.remove(&target);
        self.reduce_reserved.retain(|(_, id, _), _| *id != contract);
        spec.status = DeliveryContractStatus::Delisted;
        self.contracts.insert(contract, spec);
        Ok(DeliveryOutcome::AdminClosed {
            contract,
            orders_expired,
            conditionals_cancelled,
            positions_settled,
            settlement_price,
            settlement_ts,
            status: DeliveryContractStatus::Delisted,
            already_closed: false,
        })
    }

    fn fresh_mark_price(
        &self,
        spec: &ContractSpec,
        now_ms: u64,
    ) -> Result<Fixed, DeliveryErrorCode> {
        let mark = self
            .mark_checkpoint
            .get(&spec.contract_id)
            .copied()
            .ok_or(DeliveryErrorCode::StaleMark)?;
        if mark.mark <= Fixed::ZERO || mark.index <= Fixed::ZERO {
            return Err(DeliveryErrorCode::InvalidSettlementPrice);
        }
        if mark.timestamp_ms > now_ms.saturating_add(spec.max_mark_age_ms)
            || now_ms.saturating_sub(mark.timestamp_ms) > spec.max_mark_age_ms
        {
            return Err(DeliveryErrorCode::StaleMark);
        }
        Ok(mark.mark)
    }

    fn set_contract_status(
        &mut self,
        contract: ContractId,
        status: DeliveryContractStatus,
        seq: u64,
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        let current = self
            .contracts
            .get(&contract)
            .map(|spec| spec.status)
            .ok_or(DeliveryErrorCode::UnknownContract)?;
        if current == DeliveryContractStatus::Delisted && status != DeliveryContractStatus::Delisted
        {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        if current == DeliveryContractStatus::Settled
            && !matches!(
                status,
                DeliveryContractStatus::Settled | DeliveryContractStatus::Delisted
            )
        {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        if status == DeliveryContractStatus::Settled
            && current != DeliveryContractStatus::Settled
            && (!self.settlements.contains_key(&contract)
                || self.has_open_orders(contract)
                || self.has_open_positions(contract))
        {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        if status == DeliveryContractStatus::Delisted
            && current != DeliveryContractStatus::Delisted
            && (current != DeliveryContractStatus::Settled
                || !self.settlements.contains_key(&contract)
                || self.has_open_orders(contract)
                || self.has_open_positions(contract))
        {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        if status == DeliveryContractStatus::Settling
            && current != DeliveryContractStatus::Settling
            && !self.settlements.contains_key(&contract)
        {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        if status == DeliveryContractStatus::ExpiryHalt
            && current != DeliveryContractStatus::ExpiryHalt
        {
            // Pending mark-price conditionals hold collateral too; cancel
            // them at expiry halt so settlement cannot strand frozen funds.
            self.cancel_pending_conditionals(contract, seq)?;
        }
        if status == DeliveryContractStatus::Delisted {
            let target = self
                .contracts
                .get(&contract)
                .map(|spec| spec.target)
                .unwrap_or(contract as TargetId);
            self.target_status.remove(&target);
            self.settlement_cursor.remove(&contract);
            self.reduce_reserved.retain(|(_, id, _), _| *id != contract);
        }
        if let Some(spec) = self.contracts.get_mut(&contract) {
            spec.status = status;
        }
        Ok(DeliveryOutcome::ContractStatus { contract, status })
    }

    #[allow(clippy::too_many_arguments)]
    fn settle_delivery_batch(
        &mut self,
        contract: ContractId,
        epoch: u64,
        settlement_price: Fixed,
        settlement_ts: u64,
        window_start_ms: u64,
        window_end_ms: u64,
        sample_count: u32,
        evidence: &str,
        max_positions: u32,
        seq: u64,
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        let spec = self
            .contracts
            .get(&contract)
            .cloned()
            .ok_or(DeliveryErrorCode::UnknownContract)?;
        if settlement_price <= Fixed::ZERO
            || epoch == 0
            || sample_count < spec.min_settlement_samples
            || window_end_ms <= window_start_ms
            || evidence.len() > MAX_DECISION_TEXT
        {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        if let Some(existing) = self.settlements.get(&contract) {
            if existing.epoch != epoch
                || existing.settlement_price != settlement_price
                || existing.settlement_ts != settlement_ts
            {
                return Err(DeliveryErrorCode::SettlementConflict);
            }
            if matches!(
                spec.status,
                DeliveryContractStatus::Settled | DeliveryContractStatus::Delisted
            ) {
                return Ok(DeliveryOutcome::Settlement {
                    contract,
                    epoch,
                    settlement_price,
                    settled: 0,
                    remaining: 0,
                    done: true,
                });
            }
        } else {
            if spec.status != DeliveryContractStatus::ExpiryHalt {
                return Err(DeliveryErrorCode::ContractNotTrading);
            }
            if self.has_open_orders(contract) {
                return Err(DeliveryErrorCode::SettlementPendingOrders);
            }
            self.settlements.insert(
                contract,
                DeliverySettlement {
                    contract,
                    epoch,
                    settlement_price,
                    settlement_ts,
                    window_start_ms,
                    window_end_ms,
                    sample_count,
                    evidence: evidence.to_string(),
                    created_seq: seq,
                },
            );
            if let Some(current) = self.contracts.get_mut(&contract) {
                current.status = DeliveryContractStatus::Settling;
            }
            self.settlement_cursor.insert(contract, None);
        }
        let cursor = self.settlement_cursor.get(&contract).copied().flatten();
        let mut users: Vec<UserId> = self
            .positions
            .iter()
            .filter(|((user, position_contract), position)| {
                *position_contract == contract
                    && position.is_open()
                    && cursor.is_none_or(|cursor| *user > cursor)
            })
            .map(|((user, _), _)| *user)
            .collect();
        users.sort_unstable();
        let limit = max_positions.clamp(1, 4096) as usize;
        let batch: Vec<UserId> = users.into_iter().take(limit).collect();
        let mut settled = 0u32;
        let mut last_user = None;
        for user in batch {
            self.settle_delivery_position(contract, user, settlement_price, epoch, seq)?;
            settled += 1;
            last_user = Some(user);
        }
        let remaining = self
            .positions
            .values()
            .filter(|position| position.contract == contract && position.is_open())
            .count() as u32;
        if remaining == 0 {
            if let Some(current) = self.contracts.get_mut(&contract) {
                current.status = DeliveryContractStatus::Settled;
            }
            self.settlement_cursor.remove(&contract);
        } else if let Some(cursor) = self.settlement_cursor.get_mut(&contract) {
            *cursor = last_user;
        }
        Ok(DeliveryOutcome::Settlement {
            contract,
            epoch,
            settlement_price,
            settled,
            remaining,
            done: remaining == 0,
        })
    }

    fn settle_delivery_position(
        &mut self,
        contract: ContractId,
        user: UserId,
        settlement_price: Fixed,
        _epoch: u64,
        seq: u64,
    ) -> Result<(), DeliveryErrorCode> {
        let spec = self
            .contracts
            .get(&contract)
            .cloned()
            .ok_or(DeliveryErrorCode::UnknownContract)?;
        let Some(position) = self.positions.get(&(user, contract)).copied() else {
            return Ok(());
        };
        if !position.is_open() {
            return Ok(());
        }
        let asset = spec.base_asset;
        let gross = math::settlement_pnl(&position, settlement_price, spec.contract_multiplier)
            .unwrap_or(Fixed::ZERO);
        let fee = math::settlement_fee(
            position.size.abs(),
            spec.contract_multiplier,
            settlement_price,
            spec.settlement_fee_rate(),
        )
        .unwrap_or(Fixed::ZERO);
        let clearing = AccountKey::clearing(asset);
        let fee_account = AccountKey::fee(asset);
        // Release isolated margin back to available before applying PnL/fee.
        if position.margin > Fixed::ZERO {
            self.user_held(user, asset).held -= position.margin;
            self.user_available(user, asset).available += position.margin;
        }
        let mut remaining_loss = Fixed::ZERO;
        let remaining_fee = if gross >= Fixed::ZERO {
            if gross > Fixed::ZERO {
                self.accounts.entry(clearing).or_default().available -= gross;
                self.user_available(user, asset).available += gross;
            }
            let available = self.available(user, asset).max(Fixed::ZERO);
            let pay_fee = available.min(fee).max(Fixed::ZERO);
            self.user_available(user, asset).available -= pay_fee;
            self.accounts.entry(fee_account).or_default().available += pay_fee;
            fee - pay_fee
        } else {
            let loss = -gross;
            let available = self.available(user, asset).max(Fixed::ZERO);
            let pay_loss = available.min(loss).max(Fixed::ZERO);
            self.user_available(user, asset).available -= pay_loss;
            self.accounts.entry(clearing).or_default().available += pay_loss;
            remaining_loss = loss - pay_loss;
            let after_loss = self.available(user, asset).max(Fixed::ZERO);
            let pay_fee = after_loss.min(fee).max(Fixed::ZERO);
            self.user_available(user, asset).available -= pay_fee;
            self.accounts.entry(fee_account).or_default().available += pay_fee;
            fee - pay_fee
        };
        let uncovered = remaining_loss + remaining_fee;
        let mut shortfall = uncovered;
        if uncovered > Fixed::ZERO {
            let balance = self
                .insurance_pools
                .get(&spec.insurance_pool)
                .map_or(Fixed::ZERO, |fund| fund.balance.max(Fixed::ZERO));
            let draw = balance.min(uncovered);
            if draw > Fixed::ZERO {
                if let Some(fund) = self.insurance_pools.get_mut(&spec.insurance_pool) {
                    fund.balance -= draw;
                }
                self.accounts
                    .entry(AccountKey::insurance(spec.insurance_pool, asset))
                    .or_default()
                    .available -= draw;
                let mut left = draw;
                let pay_loss = remaining_loss.min(left);
                self.accounts.entry(clearing).or_default().available += pay_loss;
                left -= pay_loss;
                let pay_fee = remaining_fee.min(left);
                self.accounts.entry(fee_account).or_default().available += pay_fee;
                shortfall = uncovered - draw;
            }
        }
        let old_position = position;
        self.positions.remove(&(user, contract));
        self.user_positions.remove(&(user, contract));
        if let Some(users) = self.contract_positions.get_mut(&contract) {
            users.remove(&user);
            if users.is_empty() {
                self.contract_positions.remove(&contract);
            }
        }
        self.update_risk_index(
            contract,
            user,
            old_position.liquidation_price,
            old_position.size,
            Fixed::ZERO,
            Fixed::ZERO,
        );
        let open_interest = self
            .open_interest
            .get(&contract)
            .copied()
            .unwrap_or(Fixed::ZERO)
            - old_position.size.abs();
        if open_interest > Fixed::ZERO {
            self.open_interest.insert(contract, open_interest);
        } else {
            self.open_interest.remove(&contract);
        }
        if let Some(count) = self.position_counts.get_mut(&contract) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.position_counts.remove(&contract);
            }
        }
        self.refresh_adl_position(
            contract,
            user,
            old_position,
            Position::empty(user, contract),
        );
        self.settlement_records.insert(
            (contract, user),
            DeliverySettlementRecord {
                contract,
                user,
                contracts: old_position.size.abs(),
                entry_price: old_position.entry_price,
                settlement_price,
                realized_pnl: gross,
                settlement_fee: fee,
                shortfall,
                long: old_position.size.raw() > 0,
                seq,
            },
        );
        Ok(())
    }

    fn transfer(
        &mut self,
        transfer_id: TransferId,
        user: UserId,
        asset: AssetId,
        amount: Fixed,
        credit: bool,
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        let record = TransferRecord {
            user,
            asset,
            amount,
            credit,
        };
        if let Some(existing) = self.seen_transfers.get(&transfer_id) {
            if *existing != record {
                return Err(DeliveryErrorCode::TransferConflict);
            }
            let view = self.account_view(user, asset);
            return Ok(DeliveryOutcome::Applied {
                available: view.available,
                held: view.held,
            });
        }
        if amount <= Fixed::ZERO {
            return Err(DeliveryErrorCode::InvalidOrder);
        }

        if credit {
            self.external(asset).available -= amount;
            self.user_available(user, asset).available += amount;
        } else {
            if self.available(user, asset) < amount {
                return Err(DeliveryErrorCode::InsufficientCollateral);
            }
            self.user_available(user, asset).available -= amount;
            self.external(asset).available += amount;
        }
        self.seen_transfers.insert(transfer_id, record);
        let view = self.account_view(user, asset);
        Ok(DeliveryOutcome::Applied {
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
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        if amount <= Fixed::ZERO || transfer_id & BRIDGE_REF_NAMESPACE != 0 {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        if let Some(existing) = self.bridge_transfers.get(&transfer_id) {
            if existing.user != user
                || existing.asset != asset
                || existing.amount != amount
                || existing.direction != direction
            {
                return Err(DeliveryErrorCode::TransferConflict);
            }
            return Ok(DeliveryOutcome::BridgeTransfer {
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
        self.user_bridge_transfers
            .entry(user)
            .or_default()
            .insert((now_ms, transfer_id));
        self.bridge_transfers.insert(transfer_id, transfer);
        Ok(DeliveryOutcome::BridgeTransfer {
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
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        let transfer = self
            .bridge_transfers
            .get(&transfer_id)
            .ok_or(DeliveryErrorCode::UnknownBridgeTransfer)?;
        if transfer.state == to {
            return Ok(DeliveryOutcome::BridgeTransfer {
                transfer_id,
                direction: transfer.direction,
                state: transfer.state,
            });
        }
        if bridge_next(transfer.direction, transfer.state) != Some(to) {
            return Err(DeliveryErrorCode::InvalidBridgeTransition);
        }
        let (created_ms, direction, terminal) = {
            let transfer = self
                .bridge_transfers
                .get_mut(&transfer_id)
                .ok_or(DeliveryErrorCode::UnknownBridgeTransfer)?;
            transfer.state = to;
            transfer.updated_ms = now_ms;
            transfer.updated_seq = seq;
            (transfer.created_ms, transfer.direction, to.is_terminal())
        };
        if terminal {
            self.bridge_pending.remove(&(created_ms, transfer_id));
            self.record_terminal_bridge_transfer(transfer_id);
        }
        Ok(DeliveryOutcome::BridgeTransfer {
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
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        if reason.len() > MAX_DECISION_TEXT {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        let transfer = self
            .bridge_transfers
            .get(&transfer_id)
            .ok_or(DeliveryErrorCode::UnknownBridgeTransfer)?;
        if transfer.state == BridgeState::Complete {
            return Err(DeliveryErrorCode::InvalidBridgeTransition);
        }
        let (created_ms, direction) = {
            let transfer = self
                .bridge_transfers
                .get_mut(&transfer_id)
                .ok_or(DeliveryErrorCode::UnknownBridgeTransfer)?;
            if transfer.state != BridgeState::Failed {
                transfer.reason = reason.to_string();
                transfer.updated_ms = now_ms;
                transfer.updated_seq = seq;
            }
            transfer.state = BridgeState::Failed;
            (transfer.created_ms, transfer.direction)
        };
        self.bridge_pending.remove(&(created_ms, transfer_id));
        self.record_terminal_bridge_transfer(transfer_id);
        Ok(DeliveryOutcome::BridgeTransfer {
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
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        if spot_escrow < Fixed::ZERO || liability < Fixed::ZERO || reason.len() > MAX_DECISION_TEXT
        {
            return Err(DeliveryErrorCode::InvalidOrder);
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
        Ok(DeliveryOutcome::BridgeBacking { asset, backed })
    }

    /// Minimum base-coin hold for a new order: initial margin (zero for
    /// reduce-only orders, which cannot increase exposure) plus the
    /// worst-case non-negative fee reserve.
    fn required_order_hold(
        spec: &ContractSpec,
        volume: Fixed,
        price: Fixed,
        leverage: u32,
        reduce_only: bool,
    ) -> Option<Fixed> {
        let margin = if reduce_only {
            Fixed::ZERO
        } else {
            spec.initial_margin(volume, price, leverage)?
        };
        let fee_rate = spec
            .maker_fee_rate
            .max(spec.taker_fee_rate)
            .max(Fixed::ZERO);
        let fee = math::fee_base(volume, spec.contract_multiplier, price, fee_rate)?;
        Some(margin + fee)
    }

    #[allow(clippy::too_many_arguments)]
    fn place_intent(
        &mut self,
        order_id: OrderId,
        client_key: ClientKey,
        user: UserId,
        contract: ContractId,
        side: OrderSide,
        price: Fixed,
        volume: Fixed,
        leverage: u32,
        reduce_only: bool,
        hold_id: HoldId,
        hold_amount: Fixed,
        engine_order: matchengine_raft::order_book::Order,
        client_order_id: Option<&str>,
        seq: u64,
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        let spec = self
            .contracts
            .get(&contract)
            .cloned()
            .ok_or(DeliveryErrorCode::UnknownContract)?;
        validate_engine_order(&engine_order, side, price, volume, &spec)?;
        if price <= Fixed::ZERO
            || volume <= Fixed::ZERO
            || volume > spec.max_order
            || hold_amount < Fixed::ZERO
            || leverage == 0
            || leverage > spec.max_leverage
        {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        // The client key is the idempotency key. A retry with the same terms
        // returns the existing intent even after the target moved close-only;
        // only a genuinely new order is gated.
        if let Some(existing_id) = self.client_keys.get(&(user, client_key)).copied() {
            let existing = self
                .orders
                .get(&existing_id)
                .copied()
                .ok_or(DeliveryErrorCode::UnknownOrder)?;
            if existing.contract != contract
                || existing.side != side
                || existing.price != price
                || existing.volume != volume
                || existing.leverage != leverage
                || existing.reduce_only != reduce_only
            {
                return Err(DeliveryErrorCode::DuplicateClientKey);
            }
            if let Some(raw) = client_order_id.filter(|raw| !raw.is_empty()) {
                match self.client_order_ids.get(&existing_id) {
                    Some(stored) if stored != raw => {
                        return Err(DeliveryErrorCode::DuplicateClientKey);
                    }
                    None => {
                        self.client_order_ids.insert(existing_id, raw.to_string());
                    }
                    Some(_) => {}
                }
            }
            let view = self.account_view(user, existing.hold_asset);
            return Ok(DeliveryOutcome::Intent {
                order_id: existing.id,
                hold_id: existing.hold_id,
                state: existing.state,
                available: view.available,
                held: view.held,
            });
        }
        let status_allows = if reduce_only {
            spec.status.accepts_reduction()
        } else {
            spec.status.accepts_new_risk()
        };
        if !status_allows {
            return Err(DeliveryErrorCode::ContractNotTrading);
        }
        if self.target_closed(spec.target) && !reduce_only {
            return Err(DeliveryErrorCode::TargetClosed);
        }
        if !reduce_only && !self.bridge_backed(spec.base_asset) {
            return Err(DeliveryErrorCode::BridgeNotBacked);
        }
        if self.orders.contains_key(&order_id) {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        // A reduce-only order cannot increase exposure, so it posts no
        // initial margin; its required hold is the worst-case fee reserve.
        // Validate the requirement before the balance check and hold only that
        // fee reserve even if the submitter sent a larger full-margin hold.
        let required = Self::required_order_hold(&spec, volume, price, leverage, reduce_only)
            .ok_or(DeliveryErrorCode::InvalidOrder)?;
        if hold_amount < required {
            return Err(DeliveryErrorCode::InsufficientCollateral);
        }
        let held_amount = if reduce_only { required } else { hold_amount };
        if self.available(user, spec.base_asset) < held_amount {
            return Err(DeliveryErrorCode::InsufficientCollateral);
        }
        let current = self
            .positions
            .get(&(user, contract))
            .map_or(Fixed::ZERO, |position| position.size);
        let reserved = if reduce_only {
            self.reserved_reduce_volume(user, contract, side, order_id)
        } else {
            Fixed::ZERO
        };
        if reduce_only
            && (current == Fixed::ZERO
                || current.raw().signum() == side.sign()
                || volume + reserved > current.abs())
        {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        let projected = current + Fixed::from_raw(volume.raw() * side.sign());
        if projected.abs() > spec.max_position {
            return Err(DeliveryErrorCode::PositionLimit);
        }

        self.user_available(user, spec.base_asset).available -= held_amount;
        self.user_held(user, spec.base_asset).held += held_amount;
        if held_amount > Fixed::ZERO {
            self.holds.insert(
                hold_id,
                Hold {
                    id: hold_id,
                    user,
                    asset: spec.base_asset,
                    remaining: held_amount,
                    order_id: Some(order_id),
                },
            );
        }
        let order = OrderIntent {
            id: order_id,
            client_key,
            user,
            contract,
            side,
            price,
            volume,
            filled_volume: Fixed::ZERO,
            reduce_only,
            leverage,
            hold_id,
            hold_asset: spec.base_asset,
            hold_amount: held_amount,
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
        self.insert_order(order);
        self.client_keys.insert((user, client_key), order_id);
        if let Some(raw) = client_order_id.filter(|raw| !raw.is_empty()) {
            self.client_order_ids.insert(order_id, raw.to_string());
        }
        if reduce_only {
            self.adjust_reduce_reserved(user, contract, side, volume);
        }
        self.push_outbox(order_id, OutboxKind::Submit, OutboxState::Pending, seq);
        let view = self.account_view(user, spec.base_asset);
        Ok(DeliveryOutcome::Intent {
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
        contract: ContractId,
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
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        let spec = self
            .contracts
            .get(&contract)
            .cloned()
            .ok_or(DeliveryErrorCode::UnknownContract)?;
        if trigger_source == TriggerSource::Last {
            return Err(DeliveryErrorCode::TriggerSourceUnsupported);
        }
        validate_engine_order(&engine_order, side, price, volume, &spec)?;
        if price <= Fixed::ZERO
            || trigger_price <= Fixed::ZERO
            || volume <= Fixed::ZERO
            || volume > spec.max_order
            || leverage == 0
            || leverage > spec.max_leverage
        {
            return Err(DeliveryErrorCode::InvalidOrder);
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
                .ok_or(DeliveryErrorCode::UnknownConditional)?;
            if existing.contract != contract
                || existing.side != side
                || existing.price != price
                || existing.volume != volume
                || existing.reduce_only != reduce_only
                || existing.trigger_kind != trigger_kind
                || existing.trigger_price != trigger_price
            {
                return Err(DeliveryErrorCode::DuplicateClientKey);
            }
            let view = self.account_view(user, existing.hold_asset);
            return Ok(DeliveryOutcome::Conditional {
                order_id: existing.id,
                hold_id: existing.hold_id,
                state: existing.state,
                available: view.available,
                held: view.held,
            });
        }
        let status_allows = if reduce_only {
            spec.status.accepts_reduction()
        } else {
            spec.status.accepts_new_risk()
        };
        if !status_allows {
            return Err(DeliveryErrorCode::ContractNotTrading);
        }
        if self.target_closed(spec.target) && !reduce_only {
            return Err(DeliveryErrorCode::TargetClosed);
        }
        if !reduce_only && !self.bridge_backed(spec.base_asset) {
            return Err(DeliveryErrorCode::BridgeNotBacked);
        }
        if self.orders.contains_key(&order_id) || self.conditionals.contains_key(&order_id) {
            return Err(DeliveryErrorCode::InvalidOrder);
        }

        let hold_amount = Self::required_order_hold(&spec, volume, price, leverage, reduce_only)
            .ok_or(DeliveryErrorCode::InvalidOrder)?;
        if self.available(user, spec.base_asset) < hold_amount {
            return Err(DeliveryErrorCode::InsufficientCollateral);
        }
        if hold_amount > Fixed::ZERO {
            self.user_available(user, spec.base_asset).available -= hold_amount;
            self.user_held(user, spec.base_asset).held += hold_amount;
            self.holds.insert(
                order_id,
                Hold {
                    id: order_id,
                    user,
                    asset: spec.base_asset,
                    remaining: hold_amount,
                    order_id: Some(order_id),
                },
            );
        }
        let conditional = ConditionalOrder {
            id: order_id,
            client_key,
            user,
            contract,
            side,
            price,
            volume,
            leverage,
            reduce_only,
            trigger_kind,
            trigger_price,
            trigger_source,
            hold_id: order_id,
            hold_asset: spec.base_asset,
            hold_amount,
            decision_id: None,
            engine_order,
            state: ConditionalState::Pending,
            created_seq: seq,
            updated_seq: seq,
        };
        self.conditional_index
            .entry(contract)
            .or_default()
            .insert(TriggerKey::new(&conditional));
        self.user_conditionals
            .entry(conditional.user)
            .or_default()
            .insert((conditional.created_seq, order_id));
        self.conditionals.insert(order_id, conditional);
        self.conditional_client_keys
            .insert((user, client_key), order_id);
        let view = self.account_view(user, spec.base_asset);
        Ok(DeliveryOutcome::Conditional {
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
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        let mut conditional = self
            .conditionals
            .get(&order_id)
            .cloned()
            .ok_or(DeliveryErrorCode::UnknownConditional)?;
        match conditional.state {
            ConditionalState::Cancelled => {
                let view = self.account_view(conditional.user, conditional.hold_asset);
                return Ok(DeliveryOutcome::Conditional {
                    order_id,
                    hold_id: conditional.hold_id,
                    state: conditional.state,
                    available: view.available,
                    held: view.held,
                });
            }
            ConditionalState::Triggered => {
                // The trigger already created the order; cancel that instead.
                return Err(DeliveryErrorCode::InvalidOrder);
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
        self.user_conditionals
            .entry(conditional.user)
            .or_default()
            .insert((conditional.created_seq, order_id));
        self.conditionals.insert(order_id, conditional);
        self.record_terminal_conditional(order_id);
        let view = self.account_view(user, hold_asset);
        Ok(DeliveryOutcome::Conditional {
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
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        if reason.len() > MAX_DECISION_TEXT || evidence.len() > MAX_DECISION_TEXT {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        let mut conditional = self
            .conditionals
            .get(&order_id)
            .cloned()
            .ok_or(DeliveryErrorCode::UnknownConditional)?;
        if conditional.trigger_kind != trigger_kind {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        match conditional.state {
            ConditionalState::Triggered => {
                if conditional.decision_id == Some(decision_id) {
                    let state = self
                        .orders
                        .get(&order_id)
                        .map_or(OrderState::PendingSubmit, |order| order.state);
                    let view = self.account_view(conditional.user, conditional.hold_asset);
                    return Ok(DeliveryOutcome::Triggered {
                        decision_id,
                        order_id,
                        state,
                        available: view.available,
                        held: view.held,
                    });
                }
                return Err(DeliveryErrorCode::DecisionConflict);
            }
            ConditionalState::Cancelled => return Err(DeliveryErrorCode::InvalidOrder),
            ConditionalState::Pending => {}
        }
        if mark <= Fixed::ZERO || mark_epoch == 0 {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        if mark_epoch < self.mark_epoch {
            return Err(DeliveryErrorCode::StaleMark);
        }
        if !trigger_crossed(
            conditional.trigger_kind,
            conditional.side,
            conditional.trigger_price,
            mark,
        ) {
            return Err(DeliveryErrorCode::TriggerNotCrossed);
        }
        if conditional.trigger_source != TriggerSource::Mark {
            return Err(DeliveryErrorCode::TriggerSourceUnsupported);
        }
        let spec = self
            .contracts
            .get(&conditional.contract)
            .cloned()
            .ok_or(DeliveryErrorCode::UnknownContract)?;
        if self.target_closed(spec.target) && !conditional.reduce_only {
            return Err(DeliveryErrorCode::TargetClosed);
        }
        if !conditional.reduce_only && !self.bridge_backed(spec.base_asset) {
            return Err(DeliveryErrorCode::BridgeNotBacked);
        }

        let position = self
            .positions
            .get(&(conditional.user, conditional.contract))
            .copied();
        if let Some(position) = position
            && position.is_open()
            && position_seq != 0
            && position.updated_seq != position_seq
        {
            return Err(DeliveryErrorCode::StalePosition);
        }
        if conditional.reduce_only {
            let Some(position) = position.filter(Position::is_open) else {
                return Err(DeliveryErrorCode::StalePosition);
            };
            let reserved = self.reserved_reduce_volume(
                conditional.user,
                conditional.contract,
                conditional.side,
                conditional.id,
            );
            if position.updated_seq != position_seq
                || position.size.raw().signum() == conditional.side.sign()
                || conditional.volume + reserved > position.size.abs()
            {
                return Err(DeliveryErrorCode::StalePosition);
            }
        } else {
            let current = position.map_or(Fixed::ZERO, |position| position.size);
            let projected =
                current + Fixed::from_raw(conditional.volume.raw() * conditional.side.sign());
            if projected.abs() > spec.max_position {
                return Err(DeliveryErrorCode::PositionLimit);
            }
        }
        if conditional.hold_amount > Fixed::ZERO
            && self
                .holds
                .get(&conditional.hold_id)
                .is_none_or(|hold| hold.remaining < conditional.hold_amount)
        {
            return Err(DeliveryErrorCode::InvalidOrder);
        }

        let order = OrderIntent {
            id: conditional.id,
            client_key: conditional.client_key,
            user: conditional.user,
            contract: conditional.contract,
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
        self.insert_order(order);
        if conditional.reduce_only {
            self.adjust_reduce_reserved(
                conditional.user,
                conditional.contract,
                conditional.side,
                conditional.volume,
            );
        }
        self.push_outbox(order_id, OutboxKind::Submit, OutboxState::Pending, seq);
        self.remove_conditional_index(&conditional);
        conditional.state = ConditionalState::Triggered;
        conditional.decision_id = Some(decision_id);
        conditional.updated_seq = seq;
        let user = conditional.user;
        let hold_asset = conditional.hold_asset;
        self.user_conditionals
            .entry(conditional.user)
            .or_default()
            .insert((conditional.created_seq, order_id));
        self.conditionals.insert(order_id, conditional);
        self.record_terminal_conditional(order_id);
        self.push_decision(DecisionRecord {
            decision_id,
            order_id,
            user,
            contract: self
                .conditionals
                .get(&order_id)
                .map_or(0, |conditional| conditional.contract),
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
        Ok(DeliveryOutcome::Triggered {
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
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        if target == 0 || reason.len() > MAX_DECISION_TEXT {
            return Err(DeliveryErrorCode::InvalidOrder);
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
        Ok(DeliveryOutcome::TargetStatus { target, close_only })
    }

    fn target_closed(&self, target: TargetId) -> bool {
        self.target_status
            .get(&target)
            .is_some_and(|status| status.close_only)
    }

    fn remove_conditional_index(&mut self, conditional: &ConditionalOrder) {
        let empty = if let Some(index) = self.conditional_index.get_mut(&conditional.contract) {
            index.remove(&TriggerKey::new(conditional));
            index.is_empty()
        } else {
            false
        };
        if empty {
            self.conditional_index.remove(&conditional.contract);
        }
    }

    fn push_decision(&mut self, record: DecisionRecord) {
        let decision_id = record.decision_id;
        self.decisions.insert(decision_id, record);
        self.decision_queue.push_back(decision_id);
        self.prune_decisions_to(MAX_DECISIONS);
    }

    /// Evicts the oldest decisions until the queue is at most `cap`, but never
    /// evicts a decision whose order can still fill: a liquidation fill reads
    /// the decision's settlement terms from this map. If every decision is
    /// pinned, the queue may stay above the cap until those orders terminate;
    /// that is bounded by the open liquidation/conditional orders.
    fn prune_decisions_to(&mut self, cap: usize) {
        // Pinned decisions (an order can still fill) cannot be evicted. A
        // mass liquidation can leave tens of thousands of them at the head;
        // scan only a bounded slice per push so one new decision cannot turn
        // retention into an O(open-decisions) walk.
        const MAX_SCAN: usize = 128;
        while self.decision_queue.len() > cap {
            let mut scanned = 0;
            let mut evicted = false;
            while scanned < MAX_SCAN && scanned < self.decision_queue.len() {
                let Some(candidate) = self.decision_queue.pop_front() else {
                    break;
                };
                let pinned = self.decisions.get(&candidate).is_some_and(|decision| {
                    self.orders
                        .get(&decision.order_id)
                        .is_some_and(|order| !order.state.is_terminal())
                });
                if pinned {
                    self.decision_queue.push_back(candidate);
                    scanned += 1;
                } else {
                    self.decisions.remove(&candidate);
                    evicted = true;
                    break;
                }
            }
            if !evicted {
                break;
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
        postings: &[DeliveryPosting],
        seq: u64,
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        if let Some(existing) = self.engine_cursors.get(&(target, engine_id))
            && cursor < *existing
        {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        let mut skipped = 0u32;
        let existing_cursor = self.engine_cursors.get(&(target, engine_id)).copied();
        for posting in postings {
            let key = (target, posting.event_id.log_index, posting.event_id.ordinal);
            if self.seen_fills.contains(&key)
                || existing_cursor.is_some_and(|cursor| posting.event_id <= cursor)
            {
                skipped += 1;
                continue;
            }
            if posting.kind == DeliveryEventKind::Fill {
                let order_id = self
                    .resolve_sequence(target, posting.order_sequence)
                    .ok_or(DeliveryErrorCode::UnknownSequence)?;
                let order = self
                    .orders
                    .get(&order_id)
                    .ok_or(DeliveryErrorCode::UnknownOrder)?;
                let terminal_contract = self
                    .contracts
                    .get(&order.contract)
                    .is_some_and(|spec| spec.status.is_terminal());
                if terminal_contract {
                    continue;
                }
                let expected_side = match posting.role {
                    crate::types::PostingRole::Taker => posting.side,
                    crate::types::PostingRole::Maker => posting.side.opposite(),
                };
                if order.side != expected_side
                    || posting.price <= Fixed::ZERO
                    || posting.volume <= Fixed::ZERO
                    || posting.volume > order.open_volume()
                {
                    return Err(DeliveryErrorCode::InvalidOrder);
                }
            }
        }

        let mut applied = 0u32;
        let mut last = self.engine_cursors.get(&(target, engine_id)).copied();
        for posting in postings {
            let key = (target, posting.event_id.log_index, posting.event_id.ordinal);
            if self.seen_fills.contains(&key)
                || last.is_some_and(|cursor| posting.event_id <= cursor)
            {
                continue;
            }
            applied += 1;
            let resolved = self.resolve_sequence(target, posting.order_sequence);
            match posting.kind {
                DeliveryEventKind::Fill => {
                    let order_id = resolved.ok_or(DeliveryErrorCode::UnknownSequence)?;
                    let terminal_contract = self
                        .orders
                        .get(&order_id)
                        .and_then(|order| self.contracts.get(&order.contract))
                        .is_some_and(|spec| spec.status.is_terminal());
                    if !terminal_contract {
                        let fee = self.fee_for_order(
                            order_id,
                            posting.price,
                            posting.volume,
                            posting.role,
                        )?;
                        self.apply_fill_to_order(
                            order_id,
                            posting.price,
                            posting.volume,
                            fee,
                            seq,
                        )?;
                    }
                }
                DeliveryEventKind::Rested => {
                    if let Some(order_id) = resolved
                        && let Some(order) = self.orders.get_mut(&order_id)
                        && !order.state.is_terminal()
                        && order.filled_volume == Fixed::ZERO
                    {
                        order.state = OrderState::Open;
                        order.updated_seq = seq;
                    }
                }
                DeliveryEventKind::Cancelled | DeliveryEventKind::Expired => {
                    if let Some(order_id) = resolved
                        && let Some(order) = self.orders.get(&order_id).copied()
                        && !order.state.is_terminal()
                    {
                        let state = match posting.kind {
                            DeliveryEventKind::Cancelled => OrderState::Cancelled,
                            _ => OrderState::Expired,
                        };
                        self.terminate_order(order_id, state, seq)?;
                    }
                }
                DeliveryEventKind::Rejected => {
                    let Some(order) = resolved.and_then(|order_id| {
                        self.orders
                            .get(&order_id)
                            .copied()
                            .map(|order| (order_id, order))
                    }) else {
                        self.record_seen_fill(key);
                        last = Some(posting.event_id);
                        continue;
                    };
                    let (order_id, order) = order;
                    if order.state.is_terminal() {
                        // A stale cancel/amend rejection after settlement has
                        // no postings, but it must retire a pending cancel so
                        // the outbox record cannot spin forever.
                        if order.cancel_pending {
                            if let Some(current) = self.orders.get_mut(&order_id) {
                                current.cancel_pending = false;
                                current.updated_seq = seq;
                            }
                            self.mark_outbox(order_id, OutboxKind::Cancel, OutboxState::Dead);
                        }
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
                DeliveryEventKind::Triggered => {}
                DeliveryEventKind::Amended => {
                    let previous_sequence =
                        posting.previous_sequence.unwrap_or(posting.order_sequence);
                    let found = self
                        .resolve_sequence(target, previous_sequence)
                        .or_else(|| self.resolve_sequence(target, posting.order_sequence));
                    if let Some(order) = found.and_then(|order_id| {
                        self.orders
                            .get(&order_id)
                            .copied()
                            .map(|order| (order_id, order))
                    }) {
                        let (order_id, order) = order;
                        if !order.state.is_terminal() {
                            if let Some(pending) = order.pending_amend
                                && pending.new_price == posting.price
                                && pending.new_volume == posting.volume
                            {
                                self.confirm_amend(order_id, seq)?;
                            }
                            if posting.order_sequence != previous_sequence
                                && self
                                    .orders
                                    .get(&order_id)
                                    .and_then(|order| order.engine_sequence)
                                    != Some(posting.order_sequence)
                            {
                                self.bind_order(
                                    order_id,
                                    engine_id,
                                    posting.order_sequence,
                                    order.cell,
                                    seq,
                                )?;
                            }
                        } else {
                            self.apply_terminal_amend_terms(
                                order_id,
                                posting.price,
                                posting.volume,
                            )?;
                            if posting.order_sequence != previous_sequence {
                                self.record_binding(
                                    target,
                                    posting.order_sequence,
                                    order_id,
                                    order.user,
                                    order.cell,
                                );
                            }
                        }
                    }
                }
            }
            self.record_seen_fill(key);
            last = Some(posting.event_id);
        }
        let final_cursor = last.map_or(cursor, |last| last.max(cursor));
        self.engine_cursors
            .insert((target, engine_id), final_cursor);
        Ok(DeliveryOutcome::PostingsIngested {
            applied,
            skipped,
            cursor: final_cursor,
        })
    }

    fn cancel_intent(
        &mut self,
        order_id: OrderId,
        seq: u64,
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(DeliveryErrorCode::UnknownOrder)?;
        let (user, hold_asset) = (order.user, order.hold_asset);
        if order.state.is_terminal() {
            // Cancelling an already-terminal order is idempotent. Retire a
            // stale cancel record and any superseded amend record instead of
            // leaving the dispatcher to retry them forever.
            self.retire_pending_amend(order_id, seq)?;
            self.mark_outbox(order_id, OutboxKind::Cancel, OutboxState::Done);
            if let Some(order) = self.orders.get_mut(&order_id) {
                order.cancel_pending = false;
                order.updated_seq = seq;
            }
            let view = self.account_view(user, hold_asset);
            return Ok(DeliveryOutcome::Applied {
                available: view.available,
                held: view.held,
            });
        }
        // A cancel supersedes a pending amend instead of failing with
        // `amend_pending` forever (for example when the ingestor has not
        // confirmed the engine's `Amended` event yet). If the dispatcher
        // already acknowledged the engine amend, keep the pending terms: the
        // cancel request reads the pending price, and the ingestor's ordered
        // `Amended` event must still confirm them after any fill ordered before
        // the amend. Otherwise retire the amend and release its hold delta.
        if order.pending_amend.is_some() {
            let amend_dispatched = self
                .outbox
                .get(&(order_id, OutboxKind::Amend))
                .is_some_and(|record| record.state == OutboxState::Done);
            if !amend_dispatched {
                self.retire_pending_amend(order_id, seq)?;
            }
        }
        if !self
            .orders
            .get(&order_id)
            .is_some_and(|order| order.cancel_pending)
            && let Some(order) = self.orders.get_mut(&order_id)
        {
            order.cancel_pending = true;
            order.updated_seq = seq;
        }
        if !self.outbox.contains_key(&(order_id, OutboxKind::Cancel)) {
            self.push_outbox(order_id, OutboxKind::Cancel, OutboxState::Pending, seq);
        }
        let view = self.account_view(user, hold_asset);
        Ok(DeliveryOutcome::Applied {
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
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(DeliveryErrorCode::UnknownOrder)?;
        if order.state.is_terminal()
            || matches!(order.state, OrderState::PendingSubmit | OrderState::Unknown)
            || order.engine_sequence.is_none()
        {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        if order.cancel_pending {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        if order.pending_amend.is_some() {
            return Err(DeliveryErrorCode::AmendPending);
        }
        if new_price <= Fixed::ZERO || new_volume <= Fixed::ZERO || new_hold_amount <= Fixed::ZERO {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        let spec = self
            .contracts
            .get(&order.contract)
            .cloned()
            .ok_or(DeliveryErrorCode::UnknownContract)?;
        if new_volume > spec.max_order {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        let old_notional =
            math::notional_base(order.open_volume(), spec.contract_multiplier, order.price)
                .unwrap_or(Fixed::ZERO);
        let new_notional = math::notional_base(new_volume, spec.contract_multiplier, new_price)
            .unwrap_or(Fixed::ZERO);
        let increases_risk = new_volume > order.open_volume() || new_notional > old_notional;
        if self.target_closed(spec.target) && !order.reduce_only && increases_risk {
            return Err(DeliveryErrorCode::TargetClosed);
        }
        if !self.bridge_backed(spec.base_asset) && !order.reduce_only && increases_risk {
            return Err(DeliveryErrorCode::BridgeNotBacked);
        }
        let required = Self::required_order_hold(
            &spec,
            new_volume,
            new_price,
            order.leverage,
            order.reduce_only,
        )
        .ok_or(DeliveryErrorCode::InvalidOrder)?;
        if new_hold_amount < required {
            return Err(DeliveryErrorCode::InsufficientCollateral);
        }
        // A reduce-only amend keeps only the fee reserve even if the caller
        // submitted a larger full-margin target.
        let target_hold = if order.reduce_only {
            required
        } else {
            new_hold_amount
        };
        let current = self
            .positions
            .get(&(order.user, order.contract))
            .map_or(Fixed::ZERO, |position| position.size);
        let reserved = if order.reduce_only {
            self.reserved_reduce_volume(order.user, order.contract, order.side, order.id)
        } else {
            Fixed::ZERO
        };
        if order.reduce_only
            && (current == Fixed::ZERO
                || current.raw().signum() == order.side.sign()
                || new_volume + reserved > current.abs())
        {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        let projected = current + Fixed::from_raw(new_volume.raw() * order.side.sign());
        if projected.abs() > spec.max_position {
            return Err(DeliveryErrorCode::PositionLimit);
        }

        let current_hold = self
            .holds
            .get(&order.hold_id)
            .map_or(Fixed::ZERO, |hold| hold.remaining);
        let mut delta_hold = Fixed::ZERO;
        let mut release_pending = Fixed::ZERO;
        if target_hold > current_hold {
            delta_hold = target_hold
                .checked_sub(current_hold)
                .ok_or(DeliveryErrorCode::InvalidOrder)?;
            if self.available(order.user, order.hold_asset) < delta_hold {
                return Err(DeliveryErrorCode::InsufficientCollateral);
            }
            self.user_available(order.user, order.hold_asset).available -= delta_hold;
            self.user_held(order.user, order.hold_asset).held += delta_hold;
            if let Some(hold) = self.holds.get_mut(&order.hold_id) {
                hold.remaining = target_hold;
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
        } else if target_hold < current_hold {
            release_pending = current_hold
                .checked_sub(target_hold)
                .ok_or(DeliveryErrorCode::InvalidOrder)?;
        }

        let order = self
            .orders
            .get_mut(&order_id)
            .ok_or(DeliveryErrorCode::UnknownOrder)?;
        order.pending_amend = Some(PendingAmend {
            new_price,
            new_volume,
            target_hold,
            previous_price: order.price,
            previous_volume: order.volume,
            previous_hold: current_hold,
            delta_hold,
            release_pending,
        });
        order.updated_seq = seq;
        let user = order.user;
        let asset = order.hold_asset;
        self.push_outbox(order_id, OutboxKind::Amend, OutboxState::Pending, seq);
        let view = self.account_view(user, asset);
        Ok(DeliveryOutcome::Applied {
            available: view.available,
            held: view.held,
        })
    }

    fn confirm_amend(
        &mut self,
        order_id: OrderId,
        seq: u64,
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(DeliveryErrorCode::UnknownOrder)?;
        let old_open = order.open_volume();
        let update_reservation = order.reduce_only && !order.state.is_terminal();
        let contract = order.contract;
        let side = order.side;
        let Some(pending) = order.pending_amend else {
            self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
            let view = self.account_view(order.user, order.hold_asset);
            return Ok(DeliveryOutcome::Applied {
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
                .ok_or(DeliveryErrorCode::UnknownOrder)?;
            order.price = pending.new_price;
            order.volume = Fixed::from_raw(
                order
                    .filled_volume
                    .raw()
                    .checked_add(pending.new_volume.raw())
                    .ok_or(DeliveryErrorCode::InvalidOrder)?,
            );
            order.hold_amount = pending.target_hold;
            order.pending_amend = None;
            order.updated_seq = seq;
            (order.user, order.hold_asset)
        };
        if update_reservation {
            self.adjust_reduce_reserved(user, contract, side, pending.new_volume - old_open);
        }
        self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
        let view = self.account_view(user, asset);
        Ok(DeliveryOutcome::Applied {
            available: view.available,
            held: view.held,
        })
    }

    fn ack_amend_dispatch(
        &mut self,
        order_id: OrderId,
        _seq: u64,
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(DeliveryErrorCode::UnknownOrder)?;
        self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
        let view = self.account_view(order.user, order.hold_asset);
        Ok(DeliveryOutcome::Applied {
            available: view.available,
            held: view.held,
        })
    }

    fn retire_pending_amend(
        &mut self,
        order_id: OrderId,
        seq: u64,
    ) -> Result<(), DeliveryErrorCode> {
        let Some(order) = self.orders.get(&order_id).copied() else {
            return Ok(());
        };
        if let Some(pending) = order.pending_amend {
            if pending.delta_hold > Fixed::ZERO {
                let remaining = self
                    .holds
                    .get(&order.hold_id)
                    .map_or(Fixed::ZERO, |hold| hold.remaining);
                self.release_hold_amount(order.hold_id, pending.delta_hold.min(remaining))?;
            }
            if let Some(order) = self.orders.get_mut(&order_id) {
                order.hold_amount = pending.previous_hold;
                order.pending_amend = None;
                order.updated_seq = seq;
            }
        }
        self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
        Ok(())
    }

    fn reject_amend(
        &mut self,
        order_id: OrderId,
        seq: u64,
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        let order = *self
            .orders
            .get(&order_id)
            .ok_or(DeliveryErrorCode::UnknownOrder)?;
        let Some(pending) = order.pending_amend else {
            self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Dead);
            let view = self.account_view(order.user, order.hold_asset);
            return Ok(DeliveryOutcome::Applied {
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
                .ok_or(DeliveryErrorCode::UnknownOrder)?;
            order.hold_amount = pending.previous_hold;
            order.pending_amend = None;
            order.updated_seq = seq;
            (order.user, order.hold_asset)
        };
        self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Dead);
        let view = self.account_view(user, asset);
        Ok(DeliveryOutcome::Applied {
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
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        let contract = self
            .orders
            .get(&order_id)
            .ok_or(DeliveryErrorCode::UnknownOrder)?
            .contract;
        let user = self
            .orders
            .get(&order_id)
            .ok_or(DeliveryErrorCode::UnknownOrder)?
            .user;
        let target = self
            .contracts
            .get(&contract)
            .ok_or(DeliveryErrorCode::UnknownContract)?
            .target;
        let order = self
            .orders
            .get_mut(&order_id)
            .ok_or(DeliveryErrorCode::UnknownOrder)?;
        if order.state.is_terminal() {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        if let Some(existing) = self.sequence_orders.get(&(target, engine_sequence))
            && *existing != order_id
        {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        let previous_sequence = order.engine_sequence;
        order.engine_id = Some(engine_id);
        order.engine_sequence = Some(engine_sequence);
        order.cell = cell;
        if matches!(order.state, OrderState::PendingSubmit | OrderState::Unknown) {
            order.state = OrderState::Open;
        }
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
        Ok(DeliveryOutcome::Bound {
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
        // Re-binding the same order/sequence (the ingestor can confirm an
        // Amended event after the dispatcher already bound the new sequence)
        // must not append a duplicate entry to the bounded router log.
        if self
            .bindings
            .get(&(target, engine_sequence))
            .is_some_and(|existing| {
                existing.order_id == order_id && existing.user == user && existing.cell == cell
            })
        {
            return;
        }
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
        self.prune_bindings_to(MAX_BINDINGS);
    }

    fn prune_bindings_to(&mut self, limit: usize) {
        while self.binding_log.len() > limit {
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
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        let order = self
            .orders
            .get(&order_id)
            .copied()
            .ok_or(DeliveryErrorCode::UnknownOrder)?;
        if order.state.is_terminal() {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        self.release_hold(&order);
        if order.reduce_only {
            self.adjust_reduce_reserved(
                order.user,
                order.contract,
                order.side,
                Fixed::from_raw(-order.open_volume().raw()),
            );
        }
        if let Some(sequence) = order.engine_sequence {
            let target = self
                .contracts
                .get(&order.contract)
                .map_or(order.contract as TargetId, |spec| spec.target);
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
        if self.active_liquidations.get(&(order.user, order.contract)) == Some(&order_id) {
            self.active_liquidations
                .remove(&(order.user, order.contract));
        }
        if self.active_adls.get(&(order.user, order.contract)) == Some(&order_id) {
            self.active_adls.remove(&(order.user, order.contract));
            if order.decision_id.is_some_and(|decision_id| {
                self.decisions
                    .get(&decision_id)
                    .is_some_and(|decision| decision.trigger_kind == TriggerKind::Adl)
            }) && let Some(position) = self.positions.get(&(order.user, order.contract)).copied()
            {
                // A canceled ADL order leaves a still-profitable position;
                // put it back into the auction index for the next scan.
                self.refresh_adl_position(order.contract, order.user, position, position);
            }
        }
        self.record_terminal_order(order_id);
        let view = self.account_view(order.user, order.hold_asset);
        Ok(DeliveryOutcome::Applied {
            available: view.available,
            held: view.held,
        })
    }

    /// Applies an accepted amend's terms to an order that the dispatcher
    /// already made terminal from an early cancel response. The order stays
    /// terminal, but late fills ordered after the engine amend still validate
    /// against the amended total volume.
    fn apply_terminal_amend_terms(
        &mut self,
        order_id: OrderId,
        price: Fixed,
        open_volume: Fixed,
    ) -> Result<(), DeliveryErrorCode> {
        let (filled_raw, pending_hold) = {
            let order = self
                .orders
                .get(&order_id)
                .ok_or(DeliveryErrorCode::UnknownOrder)?;
            (
                order.filled_volume.raw(),
                order.pending_amend.map(|pending| pending.target_hold),
            )
        };
        let volume_raw = filled_raw
            .checked_add(open_volume.raw())
            .ok_or(DeliveryErrorCode::InvalidOrder)?;
        if let Some(order) = self.orders.get_mut(&order_id) {
            order.price = price;
            order.volume = Fixed::from_raw(volume_raw);
            order.pending_amend = None;
            if let Some(target_hold) = pending_hold {
                order.hold_amount = target_hold;
            }
        }
        self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
        Ok(())
    }

    fn apply_events(
        &mut self,
        target: TargetId,
        _engine_id: u64,
        events: &[DeliveryEvent],
        seq: u64,
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        // Validate the page before mutating anything. A page is one Raft entry;
        // a partial apply would leave the cursor ambiguous. The projection
        // replays preceding in-page amend/fill/lifecycle effects so a fill is
        // checked against the order state it will actually see in the apply
        // pass (for example an `Amended` event that raises open volume ahead
        // of a later fill of that order in the same page).
        let existing_cursor = self.engine_cursors.get(&(target, _engine_id)).copied();
        let mut skipped = 0u32;
        {
            let mut projection = PageProjection::new(self);
            let mut seen_in_page: FxHashSet<FillKey> = FxHashSet::default();
            let mut cursor = existing_cursor;
            for event in events {
                let key = (target, event.event_id.log_index, event.event_id.ordinal);
                if self.seen_fills.contains(&key)
                    || seen_in_page.contains(&key)
                    || cursor.is_some_and(|cursor| event.event_id <= cursor)
                {
                    skipped += 1;
                    continue;
                }
                projection.apply_event(target, event)?;
                seen_in_page.insert(key);
                cursor = Some(event.event_id);
            }
        }

        let mut applied = 0u32;
        let mut cursor = self.engine_cursors.get(&(target, _engine_id)).copied();
        for event in events {
            let key = (target, event.event_id.log_index, event.event_id.ordinal);
            if self.seen_fills.contains(&key)
                || cursor.is_some_and(|cursor| event.event_id <= cursor)
            {
                continue;
            }
            applied += 1;
            match event.kind {
                DeliveryEventKind::Fill => {
                    let taker = self
                        .resolve_sequence(target, event.order_sequence)
                        .ok_or(DeliveryErrorCode::UnknownSequence)?;
                    let maker_sequence = event
                        .counterparty_sequence
                        .ok_or(DeliveryErrorCode::UnknownSequence)?;
                    let maker = self
                        .resolve_sequence(target, maker_sequence)
                        .ok_or(DeliveryErrorCode::UnknownSequence)?;
                    let taker_fee = self.fee_for_order(
                        taker,
                        event.price,
                        event.volume,
                        crate::types::PostingRole::Taker,
                    )?;
                    let maker_fee = self.fee_for_order(
                        maker,
                        event.price,
                        event.volume,
                        crate::types::PostingRole::Maker,
                    )?;
                    self.apply_fill_to_order(taker, event.price, event.volume, taker_fee, seq)?;
                    self.apply_fill_to_order(maker, event.price, event.volume, maker_fee, seq)?;
                }
                DeliveryEventKind::Rested => {
                    if let Some(order_id) = self.resolve_sequence(target, event.order_sequence)
                        && let Some(order) = self.orders.get_mut(&order_id)
                        && !order.state.is_terminal()
                        && order.filled_volume == Fixed::ZERO
                    {
                        order.state = OrderState::Open;
                        order.updated_seq = seq;
                    }
                }
                DeliveryEventKind::Cancelled | DeliveryEventKind::Expired => {
                    if let Some(order_id) = self.resolve_sequence(target, event.order_sequence)
                        && let Some(order) = self.orders.get(&order_id).copied()
                        && !order.state.is_terminal()
                    {
                        let state = match event.kind {
                            DeliveryEventKind::Cancelled => OrderState::Cancelled,
                            _ => OrderState::Expired,
                        };
                        self.terminate_order(order_id, state, seq)?;
                    }
                }
                DeliveryEventKind::Rejected => {
                    let Some((order_id, order)) = self
                        .resolve_sequence(target, event.order_sequence)
                        .and_then(|order_id| {
                            self.orders
                                .get(&order_id)
                                .copied()
                                .map(|order| (order_id, order))
                        })
                    else {
                        // Unbound rejection (including a sequence whose
                        // terminal order has been pruned): no postings,
                        // advance the cursor.
                        self.record_seen_fill(key);
                        cursor = Some(event.event_id);
                        continue;
                    };
                    if order.state.is_terminal() {
                        // A stale cancel/amend rejection after the order
                        // already settled has no postings, but it must retire
                        // a pending cancel so the outbox record cannot spin.
                        if order.cancel_pending {
                            if let Some(current) = self.orders.get_mut(&order_id) {
                                current.cancel_pending = false;
                                current.updated_seq = seq;
                            }
                            self.mark_outbox(order_id, OutboxKind::Cancel, OutboxState::Dead);
                        }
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
                DeliveryEventKind::Triggered => {}
                DeliveryEventKind::Amended => {
                    let previous_sequence = event.previous_sequence.unwrap_or(event.order_sequence);
                    let order = self
                        .resolve_sequence(target, previous_sequence)
                        .or_else(|| self.resolve_sequence(target, event.order_sequence))
                        .and_then(|order_id| {
                            self.orders
                                .get(&order_id)
                                .copied()
                                .map(|order| (order_id, order))
                        });
                    if let Some((order_id, order)) = order {
                        if !order.state.is_terminal() {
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
                            if event.order_sequence != previous_sequence
                                && self
                                    .orders
                                    .get(&order_id)
                                    .and_then(|order| order.engine_sequence)
                                    != Some(event.order_sequence)
                            {
                                self.bind_order(
                                    order_id,
                                    _engine_id,
                                    event.order_sequence,
                                    order.cell,
                                    seq,
                                )?;
                            }
                        } else {
                            // The dispatcher may have settled the order from an
                            // early cancel response before this amend event was
                            // consumed. Keep it terminal, but apply the amended
                            // terms so fills ordered after the amend can still
                            // use the new volume.
                            self.apply_terminal_amend_terms(order_id, event.price, event.volume)?;
                            if event.order_sequence != previous_sequence {
                                self.record_binding(
                                    target,
                                    event.order_sequence,
                                    order_id,
                                    order.user,
                                    order.cell,
                                );
                            }
                        }
                    }
                }
            }
            self.record_seen_fill(key);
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
        Ok(DeliveryOutcome::Ingested {
            applied,
            skipped,
            cursor: cursor.unwrap_or(EventId {
                log_index: 0,
                ordinal: 0,
            }),
        })
    }

    fn fee_for_order(
        &self,
        order_id: OrderId,
        price: Fixed,
        volume: Fixed,
        role: crate::types::PostingRole,
    ) -> Result<Fixed, DeliveryErrorCode> {
        let order = self
            .orders
            .get(&order_id)
            .ok_or(DeliveryErrorCode::UnknownOrder)?;
        let spec = self
            .contracts
            .get(&order.contract)
            .ok_or(DeliveryErrorCode::UnknownContract)?;
        let rate = match role {
            crate::types::PostingRole::Taker => spec.taker_fee_rate,
            crate::types::PostingRole::Maker => spec.maker_fee_rate,
        };
        math::fee_base(volume, spec.contract_multiplier, price, rate)
            .ok_or(DeliveryErrorCode::InvalidOrder)
    }

    fn apply_fill_to_order(
        &mut self,
        order_id: OrderId,
        price: Fixed,
        volume: Fixed,
        fee: Fixed,
        seq: u64,
    ) -> Result<(), DeliveryErrorCode> {
        // Validate the reduce-only position guard before touching the order:
        // a rejected fill must not consume filled volume, change the order
        // state, or decrement the reservation index.
        let snapshot = *self
            .orders
            .get(&order_id)
            .ok_or(DeliveryErrorCode::UnknownOrder)?;
        if self
            .contracts
            .get(&snapshot.contract)
            .is_some_and(|spec| spec.status.is_terminal())
        {
            return Ok(());
        }
        let old = self
            .positions
            .get(&(snapshot.user, snapshot.contract))
            .copied()
            .unwrap_or_else(|| Position::empty(snapshot.user, snapshot.contract));
        if snapshot.reduce_only
            && (old.size == Fixed::ZERO
                || old.size.raw().signum() == snapshot.side.sign()
                || volume > old.size.abs())
        {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        if snapshot.filled_volume + volume > snapshot.volume {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        let was_terminal = snapshot.state.is_terminal();
        let previous_state = snapshot.state;
        if was_terminal {
            // The dispatcher may have settled a cancel from the engine
            // response before the ingestor consumed a fill ordered ahead of
            // it. Re-index the retained terminal order at its new sequence
            // instead of leaving a stale `(updated_seq, id)` entry.
            self.terminal_orders
                .remove(&(snapshot.updated_seq, order_id));
        }
        let (
            user,
            contract,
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
                .ok_or(DeliveryErrorCode::UnknownOrder)?;
            order.filled_volume += volume;
            order.state = if order.filled_volume >= order.volume {
                OrderState::Filled
            } else if was_terminal {
                // A fill ordered before an early terminal settlement consumes
                // volume but must not reopen a cancelled/expired order.
                previous_state
            } else {
                OrderState::PartiallyFilled
            };
            order.updated_seq = seq;
            let spec = self
                .contracts
                .get(&order.contract)
                .ok_or(DeliveryErrorCode::UnknownContract)?;
            (
                order.user,
                order.contract,
                order.side,
                spec.base_asset,
                order.leverage,
                order.hold_id,
                order.state == OrderState::Filled,
                order.decision_id,
                order.reduce_only,
            )
        };

        if order_full {
            // A full fill supersedes any pending cancel/amend. Retire their
            // outbox records and release the amend's reserved delta so the
            // dispatcher cannot retry a cancel for an order the engine no
            // longer has.
            self.retire_pending_amend(order_id, seq)?;
            self.mark_outbox(order_id, OutboxKind::Cancel, OutboxState::Done);
            if let Some(order) = self.orders.get_mut(&order_id) {
                order.cancel_pending = false;
            }
        }

        if reduce_only && !was_terminal {
            self.adjust_reduce_reserved(user, contract, side, Fixed::from_raw(-volume.raw()));
        }
        let spec = self
            .contracts
            .get(&contract)
            .cloned()
            .ok_or(DeliveryErrorCode::UnknownContract)?;
        // A reduce-only fill must never flip the position. Placement reserves
        // sibling reduce-only volume, but a normal opposite fill or a missing
        // reservation after failover can still shrink the position first;
        // that case was rejected above before the order was mutated.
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
        let liquidation = decision_id
            .and_then(|decision_id| self.decisions.get(&decision_id))
            .filter(|decision| decision.trigger_kind == TriggerKind::Liquidate)
            .cloned();
        let pnl_at = |close_price: Fixed| {
            if close_qty > Fixed::ZERO {
                let closed_signed = Fixed::from_raw(close_qty.raw() * old.size.raw().signum());
                math::realized_pnl(
                    closed_signed,
                    old.entry_price,
                    close_price,
                    spec.contract_multiplier,
                )
                .unwrap_or(Fixed::ZERO)
            } else {
                Fixed::ZERO
            }
        };
        let actual_realized = pnl_at(price);
        let entry_price = if new_size == Fixed::ZERO {
            Fixed::ZERO
        } else if close_qty == old_abs && open_qty > Fixed::ZERO {
            price
        } else if close_qty == Fixed::ZERO && open_qty > Fixed::ZERO {
            math::entry_price_after_add(old.size, old.entry_price, signed, price).unwrap_or(price)
        } else {
            old.entry_price
        };
        let released_margin = if close_qty > Fixed::ZERO && old_abs > Fixed::ZERO {
            if new_size == Fixed::ZERO {
                old.margin
            } else {
                old.margin
                    .checked_mul(close_qty)
                    .and_then(|value| value.checked_div(old_abs))
                    .unwrap_or(Fixed::ZERO)
            }
        } else {
            Fixed::ZERO
        };
        // A liquidation closes the position at its current equity: the
        // released margin is exactly the equity at the current bankruptcy
        // price. The inverse bankruptcy math is applied by the liquidator.
        let realized = if liquidation.is_some() {
            -released_margin
        } else {
            actual_realized
        };
        let margin_target = if open_qty > Fixed::ZERO {
            spec.initial_margin(open_qty, price, leverage)
                .unwrap_or(Fixed::ZERO)
        } else {
            Fixed::ZERO
        };
        let mut new_margin = old.margin - released_margin;
        if new_size == Fixed::ZERO {
            new_margin = Fixed::ZERO;
        }

        let had_position = self.positions.contains_key(&(user, contract));
        {
            let position = self
                .positions
                .entry((user, contract))
                .or_insert_with(|| Position::empty(user, contract));
            position.size = new_size;
            position.entry_price = entry_price;
            position.realized_pnl += realized;
            position.margin = new_margin;
            position.updated_seq = seq;
            position.state = if new_size == Fixed::ZERO {
                PositionState::Closed
            } else {
                PositionState::Open
            };
        }
        if !had_position {
            self.user_positions.insert((user, contract));
        }

        if released_margin > Fixed::ZERO {
            self.release_position_margin(user, quote_asset, released_margin);
        }
        if realized != Fixed::ZERO {
            self.settle_pnl(user, quote_asset, realized);
        }
        if let Some(decision) = liquidation.as_ref() {
            self.settle_liquidation_delta(
                contract,
                quote_asset,
                actual_realized,
                realized,
                price,
                close_qty,
                decision.decision_id,
                order_id,
                decision.mark,
                seq,
            );
        }
        if fee != Fixed::ZERO {
            self.charge_fee_from_hold(user, quote_asset, hold_id, fee);
        }
        if margin_target > Fixed::ZERO {
            let taken = self.take_margin(user, quote_asset, hold_id, margin_target);
            if taken > Fixed::ZERO
                && let Some(position) = self.positions.get_mut(&(user, contract))
            {
                position.margin += taken;
            }
        }

        let new_margin = self
            .positions
            .get(&(user, contract))
            .map_or(Fixed::ZERO, |position| position.margin);
        let liq = liquidation_price(entry_price, new_size, new_margin, &spec);
        if let Some(position) = self.positions.get_mut(&(user, contract)) {
            position.liquidation_price = liq;
        }

        self.update_risk_index(
            contract,
            user,
            old.liquidation_price,
            old.size,
            liq,
            new_size,
        );

        let old_abs_i = old_abs;
        let new_abs_i = new_abs;
        *self.open_interest.entry(contract).or_insert(Fixed::ZERO) += new_abs_i - old_abs_i;
        if self
            .open_interest
            .get(&contract)
            .is_some_and(|value| *value <= Fixed::ZERO)
        {
            self.open_interest.remove(&contract);
        }
        match (old_abs_i == Fixed::ZERO, new_abs_i == Fixed::ZERO) {
            (true, false) => {
                *self.position_counts.entry(contract).or_insert(0) += 1;
            }
            (false, true) => {
                if let Some(count) = self.position_counts.get_mut(&contract) {
                    *count = count.saturating_sub(1);
                }
            }
            _ => {}
        }
        if new_abs_i == Fixed::ZERO {
            if let Some(users) = self.contract_positions.get_mut(&contract) {
                users.remove(&user);
            }
        } else {
            self.contract_positions
                .entry(contract)
                .or_default()
                .insert(user);
        }

        if order_full && let Some(order) = self.orders.get(&order_id).copied() {
            self.release_hold(&order);
            if self.active_liquidations.get(&(order.user, order.contract)) == Some(&order_id) {
                self.active_liquidations
                    .remove(&(order.user, order.contract));
            }
            if self.active_adls.get(&(order.user, order.contract)) == Some(&order_id) {
                self.active_adls.remove(&(order.user, order.contract));
            }
        }
        if order_full || was_terminal {
            self.record_terminal_order(order_id);
        }
        let new_position = self
            .positions
            .get(&(user, contract))
            .copied()
            .unwrap_or_else(|| Position::empty(user, contract));
        self.refresh_adl_position(contract, user, old, new_position);
        Ok(())
    }

    /// Updates the per-contract liquidation ladder only when the key
    /// actually changes. A proportional partial close keeps the same
    /// liquidation price, so an in-place "touch" avoids the remove+insert pair
    /// (the same idea as updating a partially filled maker in the book).
    fn update_risk_index(
        &mut self,
        contract: ContractId,
        user: UserId,
        old_price: Fixed,
        old_size: Fixed,
        new_price: Fixed,
        new_size: Fixed,
    ) {
        let old_indexed = old_size != Fixed::ZERO && old_price > Fixed::ZERO;
        let new_indexed = new_size != Fixed::ZERO && new_price > Fixed::ZERO;
        let unchanged = old_indexed == new_indexed
            && (!old_indexed
                || (old_size.raw().signum() == new_size.raw().signum() && old_price == new_price));
        if unchanged {
            return;
        }
        if old_indexed && let Some(index) = self.risk_index.get_mut(&contract) {
            index.remove(old_price, old_size, user);
            if index.is_empty() {
                self.risk_index.remove(&contract);
            }
        }
        if new_indexed {
            self.risk_index
                .entry(contract)
                .or_default()
                .insert(new_price, new_size, user);
        }
    }

    fn release_hold_amount(
        &mut self,
        hold_id: HoldId,
        amount: Fixed,
    ) -> Result<(), DeliveryErrorCode> {
        if amount <= Fixed::ZERO {
            return Ok(());
        }
        let Some(hold) = self.holds.get(&hold_id).copied() else {
            return Err(DeliveryErrorCode::InvalidOrder);
        };
        if hold.remaining < amount {
            return Err(DeliveryErrorCode::InvalidOrder);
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
        contract: ContractId,
        mark: Fixed,
    ) -> Option<PositionRisk> {
        let position = *self.positions.get(&(user, contract))?;
        if position.size == Fixed::ZERO {
            return None;
        }
        let spec = self.contracts.get(&contract)?;
        let mark = if mark > Fixed::ZERO {
            mark
        } else {
            self.mark_checkpoint
                .get(&contract)
                .map_or(position.entry_price, |point| point.mark)
        };
        let unrealized_pnl = math::unrealized_pnl(
            position.size,
            position.entry_price,
            mark,
            spec.contract_multiplier,
        )
        .unwrap_or(Fixed::ZERO);
        let equity = position.margin + unrealized_pnl;
        let maintenance_margin = spec
            .maintenance_margin(position.size, mark)
            .unwrap_or(Fixed::ZERO);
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
            contract,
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
        contract: ContractId,
        mark: Fixed,
        limit: usize,
    ) -> Vec<PositionRisk> {
        let Some(index) = self.risk_index.get(&contract) else {
            return Vec::new();
        };
        let mark = if mark > Fixed::ZERO {
            mark
        } else {
            match self.mark_checkpoint.get(&contract) {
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
            if user == BACKSTOP_USER {
                continue;
            }
            if let Some(risk) = self.position_risk(user, contract, mark) {
                longs.push(risk);
            }
        }
        let mut shorts = Vec::new();
        for (&(_price, user), ()) in index.shorts.range(..=(mark, UserId::MAX)).rev() {
            if shorts.len() >= limit {
                break;
            }
            if user == BACKSTOP_USER {
                continue;
            }
            if let Some(risk) = self.position_risk(user, contract, mark) {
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

    /// Create one engine-order ADL counterparty at the bankruptcy price.
    /// The order rests at `price`, is reduce-only for the profitable
    /// counterparty, and is crossed by the liquidation IOC that follows it in
    /// the outbox. It is never booked as a margin clawback; the counterparty's
    /// foregone profit at the bankruptcy price absorbs the deficit.
    #[allow(clippy::too_many_arguments)]
    fn create_adl_order(
        &mut self,
        liquidation_decision: DecisionId,
        liquidated_user: UserId,
        user: UserId,
        contract: ContractId,
        side: OrderSide,
        price: Fixed,
        volume: Fixed,
        spec: &ContractSpec,
        mark_epoch: u64,
        mark: Fixed,
        seq: u64,
    ) -> Option<OrderId> {
        if user == liquidated_user
            || user == BACKSTOP_USER
            || price <= Fixed::ZERO
            || volume <= Fixed::ZERO
        {
            return None;
        }
        let position = *self.positions.get(&(user, contract))?;
        if !position.is_open() || position.size.raw().signum() == side.sign() {
            return None;
        }
        let decision_id = adl_decision_id(liquidation_decision, user);
        let order_id = ADL_ORDER_BASE | decision_id;
        if self.orders.contains_key(&order_id) {
            return None;
        }
        let engine_side = match side {
            OrderSide::Buy => matchengine_raft::order_book::OrderSide::Buy,
            OrderSide::Sell => matchengine_raft::order_book::OrderSide::Sell,
        };
        let mut engine_order = Order::new(engine_side, price, volume, 0);
        engine_order.live = OrderType::Limit;
        engine_order.tif = TimeInForce::Gtc;
        engine_order.symbol_id = spec.symbol_id;
        engine_order.owner_id = Some(user);
        engine_order.id = order_id as u64;
        engine_order.maker_fee_rate = Fixed::ZERO;
        engine_order.taker_fee_rate = Fixed::ZERO;
        let intent = OrderIntent {
            id: order_id,
            client_key: order_id,
            user,
            contract,
            side,
            price,
            volume,
            filled_volume: Fixed::ZERO,
            reduce_only: true,
            leverage: 1,
            hold_id: order_id,
            hold_asset: spec.base_asset,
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
        self.insert_order(intent);
        self.adjust_reduce_reserved(user, contract, side, volume);
        self.active_adls.insert((user, contract), order_id);
        self.push_outbox(order_id, OutboxKind::Submit, OutboxState::Pending, seq);
        self.push_decision(DecisionRecord {
            decision_id,
            order_id,
            user,
            contract,
            trigger_kind: TriggerKind::Adl,
            trigger_price: price,
            position_seq: position.updated_seq,
            mark_epoch,
            mark,
            reason: "engine_adl".to_string(),
            evidence: "bankruptcy_price_auction".to_string(),
            created_seq: seq,
        });
        Some(order_id)
    }

    /// Create one insurance-vault backstop order at the bankruptcy price. The
    /// order is a normal resting limit order owned by `BACKSTOP_USER`; the
    /// grouped pool funds its initial margin and the liquidation IOC crosses
    /// it after the user ADL orders. A partial/failed backstop is swept by the
    /// risk worker.
    #[allow(clippy::too_many_arguments)]
    fn create_backstop_order(
        &mut self,
        liquidation_decision: DecisionId,
        contract: ContractId,
        side: OrderSide,
        price: Fixed,
        volume: Fixed,
        spec: &ContractSpec,
        mark_epoch: u64,
        mark: Fixed,
        seq: u64,
    ) -> Option<OrderId> {
        if price <= Fixed::ZERO || volume <= Fixed::ZERO {
            return None;
        }
        let order_id = BACKSTOP_ORDER_BASE | liquidation_decision;
        if self.orders.contains_key(&order_id)
            || self.active_adls.contains_key(&(BACKSTOP_USER, contract))
        {
            return None;
        }
        let pool = spec.insurance_pool;
        let account = self
            .accounts
            .get(&AccountKey::insurance(pool, spec.base_asset))
            .map_or(Fixed::ZERO, |buckets| buckets.available);
        let fund = self
            .insurance_pools
            .get(&pool)
            .map_or(Fixed::ZERO, |fund| fund.balance);
        let available = account.min(fund).max(Fixed::ZERO);
        if available <= Fixed::ZERO {
            return None;
        }
        let leverage = spec.max_leverage.max(1);
        // Reserve enough for the initial margin plus the immediate mark loss
        // the vault would carry if it took the position at the bankruptcy
        // price. This keeps the backstop from being underfunded at the mark.
        let margin_per_unit = spec.initial_margin(Fixed::from_units(1), price, leverage)?;
        let loss_per_unit =
            math::notional_base(Fixed::from_units(1), spec.contract_multiplier, price)
                .zip(math::notional_base(
                    Fixed::from_units(1),
                    spec.contract_multiplier,
                    mark,
                ))
                .map(|(at_price, at_mark)| (at_price - at_mark).abs())
                .unwrap_or(Fixed::ZERO);
        let required_per_unit = margin_per_unit + loss_per_unit;
        if required_per_unit <= Fixed::ZERO {
            return None;
        }
        let max_volume = Self::floor_to_step(available / required_per_unit, spec.qty_step);
        let mut volume = Self::floor_to_step(volume.min(max_volume), spec.qty_step);
        let mut margin = spec.initial_margin(volume, price, leverage)?;
        // `initial_margin` rounds and applies the tier; shrink by one step and
        // recompute if the rounded margin no longer fits the vault.
        let mut attempts = 0;
        while margin > available && volume > spec.qty_step && attempts < 8 {
            volume = Self::floor_to_step(volume - spec.qty_step, spec.qty_step);
            margin = spec.initial_margin(volume, price, leverage)?;
            attempts += 1;
        }
        if volume <= Fixed::ZERO || margin <= Fixed::ZERO || margin > available {
            return None;
        }
        let funded = self.take_insurance_for_backstop(pool, spec.base_asset, margin);
        if funded < margin {
            if funded > Fixed::ZERO {
                self.accounts
                    .entry(AccountKey::insurance(pool, spec.base_asset))
                    .or_default()
                    .available += funded;
                if let Some(fund) = self.insurance_pools.get_mut(&pool) {
                    fund.balance += funded;
                }
                self.user_available(BACKSTOP_USER, spec.base_asset)
                    .available -= funded;
            }
            return None;
        }
        self.user_available(BACKSTOP_USER, spec.base_asset)
            .available -= funded;
        self.user_held(BACKSTOP_USER, spec.base_asset).held += funded;
        self.holds.insert(
            order_id,
            Hold {
                id: order_id,
                user: BACKSTOP_USER,
                asset: spec.base_asset,
                remaining: funded,
                order_id: Some(order_id),
            },
        );
        let engine_side = match side {
            OrderSide::Buy => matchengine_raft::order_book::OrderSide::Buy,
            OrderSide::Sell => matchengine_raft::order_book::OrderSide::Sell,
        };
        let mut engine_order = Order::new(engine_side, price, volume, 0);
        engine_order.live = OrderType::Limit;
        engine_order.tif = TimeInForce::Gtc;
        engine_order.symbol_id = spec.symbol_id;
        engine_order.owner_id = Some(BACKSTOP_USER);
        engine_order.id = order_id as u64;
        engine_order.maker_fee_rate = Fixed::ZERO;
        engine_order.taker_fee_rate = Fixed::ZERO;
        let decision_id = adl_decision_id(liquidation_decision, BACKSTOP_USER);
        let intent = OrderIntent {
            id: order_id,
            client_key: order_id,
            user: BACKSTOP_USER,
            contract,
            side,
            price,
            volume,
            filled_volume: Fixed::ZERO,
            reduce_only: false,
            leverage,
            hold_id: order_id,
            hold_asset: spec.base_asset,
            hold_amount: funded,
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
        self.insert_order(intent);
        self.active_adls.insert((BACKSTOP_USER, contract), order_id);
        self.push_outbox(order_id, OutboxKind::Submit, OutboxState::Pending, seq);
        self.push_decision(DecisionRecord {
            decision_id,
            order_id,
            user: BACKSTOP_USER,
            contract,
            trigger_kind: TriggerKind::Adl,
            trigger_price: price,
            position_seq: 0,
            mark_epoch,
            mark,
            reason: "backstop".to_string(),
            evidence: "insurance_vault".to_string(),
            created_seq: seq,
        });
        Some(order_id)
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
        contract: ContractId,
        position_seq: u64,
        volume: Fixed,
        mark_epoch: u64,
        mark: Fixed,
        reason: &str,
        evidence: &str,
        seq: u64,
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        self.start_liquidation_inner(
            decision_id,
            user,
            contract,
            position_seq,
            volume,
            mark_epoch,
            mark,
            reason,
            evidence,
            seq,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_liquidation_auction(
        &mut self,
        decision_id: DecisionId,
        user: UserId,
        contract: ContractId,
        position_seq: u64,
        volume: Fixed,
        mark_epoch: u64,
        mark: Fixed,
        reason: &str,
        evidence: &str,
        seq: u64,
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        self.start_liquidation_inner(
            decision_id,
            user,
            contract,
            position_seq,
            volume,
            mark_epoch,
            mark,
            reason,
            evidence,
            seq,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_liquidation_inner(
        &mut self,
        decision_id: DecisionId,
        user: UserId,
        contract: ContractId,
        position_seq: u64,
        volume: Fixed,
        mark_epoch: u64,
        mark: Fixed,
        reason: &str,
        evidence: &str,
        seq: u64,
        auction: bool,
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        if decision_id == 0
            || user == BACKSTOP_USER
            || mark <= Fixed::ZERO
            || mark_epoch == 0
            || volume <= Fixed::ZERO
            || reason.len() > MAX_DECISION_TEXT
            || evidence.len() > MAX_DECISION_TEXT
        {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        if let Some(existing) = self.decisions.get(&decision_id).cloned() {
            if existing.trigger_kind != TriggerKind::Liquidate
                || existing.user != user
                || existing.contract != contract
            {
                return Err(DeliveryErrorCode::DecisionConflict);
            }
            let state = self
                .orders
                .get(&existing.order_id)
                .map_or(OrderState::PendingSubmit, |order| order.state);
            let quote = self
                .contracts
                .get(&contract)
                .map_or(0, |spec| spec.base_asset);
            let view = self.account_view(user, quote);
            return Ok(DeliveryOutcome::Liquidation {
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
            return Err(DeliveryErrorCode::StaleMark);
        }
        let spec = self
            .contracts
            .get(&contract)
            .cloned()
            .ok_or(DeliveryErrorCode::UnknownContract)?;
        if !matches!(
            spec.status,
            DeliveryContractStatus::Trading | DeliveryContractStatus::CloseOnly
        ) {
            return Err(DeliveryErrorCode::ContractNotTrading);
        }
        let position = self
            .positions
            .get(&(user, contract))
            .copied()
            .filter(Position::is_open)
            .ok_or(DeliveryErrorCode::StalePosition)?;
        if position.updated_seq != position_seq {
            return Err(DeliveryErrorCode::StalePosition);
        }
        // One active liquidation order per position. A partial fill keeps the
        // order active until the engine terminal event; the next scan then
        // uses the new position sequence.
        if self.active_liquidations.contains_key(&(user, contract)) {
            return Err(DeliveryErrorCode::DecisionConflict);
        }
        let risk = self
            .position_risk(user, contract, mark)
            .ok_or(DeliveryErrorCode::StalePosition)?;
        let crossed = position.liquidation_price > Fixed::ZERO
            && if position.size.raw() > 0 {
                mark <= position.liquidation_price
            } else {
                mark >= position.liquidation_price
            };
        if risk.health > Fixed::from_units(1) && !crossed {
            return Err(DeliveryErrorCode::NoLiquidationNeeded);
        }
        let order_id = LIQUIDATION_ORDER_BASE | decision_id;
        if self.orders.contains_key(&order_id) {
            return Err(DeliveryErrorCode::DecisionConflict);
        }
        let side = if position.size.raw() > 0 {
            OrderSide::Sell
        } else {
            OrderSide::Buy
        };
        // Leave room for the user's own working reduce-only orders: a
        // liquidation IOC that overlaps them can fill both legs, and the
        // second fill would hit the reduce-only guard and close the target.
        // Cap to the unreserved size; when that is zero, let those orders
        // resolve and retry instead of creating an over-close.
        if volume > position.size.abs() {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        let reserved = self.reserved_reduce_volume(user, contract, side, order_id);
        let unreserved = position.size.abs().saturating_sub(reserved);
        let mut volume = volume;
        if volume > unreserved {
            volume = unreserved;
        }
        volume = Self::floor_to_step(volume, spec.qty_step);
        if volume <= Fixed::ZERO {
            return Err(DeliveryErrorCode::DecisionConflict);
        }
        if volume > spec.max_order {
            return Err(DeliveryErrorCode::InvalidOrder);
        }
        let bankruptcy_price = self.bankruptcy_price(&position, &spec);
        // Bankrupt-price auction: pair the liquidation IOC with profitable
        // counterparties at the bankruptcy price before it reaches the book.
        // Their foregone profit absorbs the deficit, so the normal fill
        // settles at current equity without a waterfall draw. The insurance
        // vault supplies a backstop order for any residual.
        let mut remaining = volume;
        if auction && bankruptcy_price > Fixed::ZERO {
            let adl_side = if side == OrderSide::Sell {
                OrderSide::Buy
            } else {
                OrderSide::Sell
            };
            // Engine orders must be tick-aligned. Round the auction price in
            // favor of the liquidated user (a small surplus goes to the pool,
            // never a deficit).
            let auction_price = if adl_side == OrderSide::Buy {
                Self::ceil_to_step(bankruptcy_price, spec.price_tick)
            } else {
                Self::floor_to_step(bankruptcy_price, spec.price_tick)
            };
            let index_mark = self
                .mark_checkpoint
                .get(&contract)
                .map_or(mark, |point| point.mark);
            self.ensure_adl_index(contract, index_mark);
            let index_exact = self.adl_index_mark.get(&contract) == Some(&mark);
            let mut selected: Vec<(Fixed, UserId, Fixed)> = Vec::new();
            // The index is keyed by the counterparty's position side, which is
            // the same as the liquidation order side.
            if let Some(candidates) = self.adl_index.get(&(contract, side)) {
                for (rank, candidate) in candidates.iter().rev() {
                    if remaining <= Fixed::ZERO {
                        break;
                    }
                    if *candidate == user
                        || *candidate == BACKSTOP_USER
                        || self.active_adls.contains_key(&(*candidate, contract))
                        || self
                            .active_liquidations
                            .contains_key(&(*candidate, contract))
                    {
                        continue;
                    }
                    let Some(candidate_position) = self.positions.get(&(*candidate, contract))
                    else {
                        continue;
                    };
                    if !candidate_position.is_open()
                        || candidate_position.size.raw().signum() == adl_side.sign()
                    {
                        continue;
                    }
                    // The index rank may be from a coarse mark; only pair a
                    // counterparty that is still profitable at this live mark.
                    // When the index was built at this exact mark, the entry
                    // already proves profitability.
                    if !index_exact
                        && self
                            .position_risk(*candidate, contract, mark)
                            .is_none_or(|risk| {
                                risk.unrealized_pnl <= Fixed::ZERO || risk.margin <= Fixed::ZERO
                            })
                    {
                        continue;
                    }
                    let reserved = self
                        .reduce_reserved
                        .get(&(*candidate, contract, adl_side))
                        .copied()
                        .unwrap_or_default();
                    let available = Self::floor_to_step(
                        candidate_position.size.abs().saturating_sub(reserved),
                        spec.qty_step,
                    );
                    let take = remaining.min(available);
                    if take <= Fixed::ZERO {
                        continue;
                    }
                    selected.push((*rank, *candidate, take));
                    remaining -= take;
                }
            }
            if let Some(candidates) = self.adl_index.get_mut(&(contract, side)) {
                for (rank, candidate, _) in &selected {
                    candidates.remove(&(*rank, *candidate));
                }
            }
            for (_, candidate, take) in selected {
                let _ = self.create_adl_order(
                    decision_id,
                    user,
                    candidate,
                    contract,
                    adl_side,
                    auction_price,
                    take,
                    &spec,
                    mark_epoch,
                    mark,
                    seq,
                );
            }
            if remaining > Fixed::ZERO {
                let _ = self.create_backstop_order(
                    decision_id,
                    contract,
                    adl_side,
                    auction_price,
                    remaining,
                    &spec,
                    mark_epoch,
                    mark,
                    seq,
                );
            }
        }
        let engine_side = match side {
            OrderSide::Buy => matchengine_raft::order_book::OrderSide::Buy,
            OrderSide::Sell => matchengine_raft::order_book::OrderSide::Sell,
        };
        // IOC limit at the contract's mark-relative band edge. It crosses
        // the book like a market order but bounds the worst accepted price and
        // keeps the liquidation inside the same band as ordinary orders.
        let band = Fixed::from_units(10_000);
        let bps = Fixed::from_units(i128::from(spec.price_band_bps.max(1)));
        let raw_price = if side == OrderSide::Sell {
            mark * (band - bps) / band
        } else {
            mark * (band + bps) / band
        };
        let price = if side == OrderSide::Sell {
            Self::floor_to_step(raw_price, spec.price_tick).max(spec.price_tick)
        } else {
            Self::ceil_to_step(raw_price, spec.price_tick)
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
            contract,
            side,
            price,
            volume,
            filled_volume: Fixed::ZERO,
            reduce_only: true,
            leverage: 1,
            hold_id: order_id,
            hold_asset: spec.base_asset,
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
        self.insert_order(intent);
        self.adjust_reduce_reserved(user, contract, side, volume);
        self.active_liquidations.insert((user, contract), order_id);
        self.push_outbox(order_id, OutboxKind::Submit, OutboxState::Pending, seq);
        self.push_decision(DecisionRecord {
            decision_id,
            order_id,
            user,
            contract,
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
        let view = self.account_view(user, spec.base_asset);
        Ok(DeliveryOutcome::Liquidation {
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
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        if amount <= Fixed::ZERO || transfer_id & INSURANCE_REF_NAMESPACE != 0 {
            return Err(DeliveryErrorCode::InvalidOrder);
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
                return Err(DeliveryErrorCode::TransferConflict);
            }
            let balance = self
                .insurance_pools
                .get(&pool)
                .map_or(Fixed::ZERO, |fund| fund.balance);
            return Ok(DeliveryOutcome::InsuranceFunded { pool, balance });
        }
        if !self.insurance_pools.contains_key(&pool) {
            return Err(DeliveryErrorCode::UnknownInsurancePool);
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
        Ok(DeliveryOutcome::InsuranceFunded { pool, balance })
    }

    /// Inverse bankruptcy price: the price where isolated equity reaches zero.
    fn bankruptcy_price(&self, position: &Position, spec: &ContractSpec) -> Fixed {
        math::bankruptcy_price(
            position.size,
            position.entry_price,
            position.margin,
            spec.contract_multiplier,
        )
        .unwrap_or(Fixed::ZERO)
    }

    #[allow(clippy::too_many_arguments)]
    /// Absorb a liquidation shortfall from the insurance pool, then
    /// profitable positions ranked by leveraged PnL (ADL), then a pro-rata
    /// socialized loss across open margins. Every debit credits
    /// `target_account`; the returned remainder is unallocated bad debt.
    fn absorb_shortfall(
        &mut self,
        contract: ContractId,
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
        let Some(spec) = self.contracts.get(&contract).cloned() else {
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
                .get(&contract)
                .map_or(Fixed::ZERO, |point| point.mark)
        };
        let mut candidates: Vec<(UserId, Fixed)> = self
            .positions
            .iter()
            .filter(|((_, position_contract), position)| {
                *position_contract == contract && position.is_open()
            })
            .filter_map(|((user, _), _)| {
                if *user == BACKSTOP_USER || self.active_adls.contains_key(&(*user, contract)) {
                    return None;
                }
                let risk = self.position_risk(*user, contract, mark)?;
                (risk.unrealized_pnl > Fixed::ZERO && risk.margin > Fixed::ZERO)
                    .then_some((*user, risk.adl_rank))
            })
            .collect();
        candidates.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
        for (user, _) in candidates {
            if remaining <= Fixed::ZERO {
                break;
            }
            let take = remaining.min(self.position_margin(user, contract));
            if take <= Fixed::ZERO {
                continue;
            }
            self.debit_margin(user, contract, quote, take, seq, &spec);
            self.accounts.entry(target_account).or_default().available += take;
            self.push_decision(DecisionRecord {
                decision_id: adl_decision_id(decision_id, user),
                order_id,
                user,
                contract,
                trigger_kind: TriggerKind::Adl,
                trigger_price: take,
                position_seq: self
                    .positions
                    .get(&(user, contract))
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
            .filter(|((_, position_contract), position)| {
                *position_contract == contract && position.is_open()
            })
            .map(|((user, _), _)| *user)
            .filter(|user| {
                *user != BACKSTOP_USER && !self.active_adls.contains_key(&(*user, contract))
            })
            .collect();
        users.sort_unstable();
        let total_notional: Fixed = users.iter().fold(Fixed::ZERO, |sum, user| {
            let size = self
                .positions
                .get(&(*user, contract))
                .map_or(Fixed::ZERO, |position| position.size);
            sum + math::notional_base(size, spec.contract_multiplier, mark).unwrap_or(Fixed::ZERO)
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
                .get(&(user, contract))
                .map_or(Fixed::ZERO, |position| position.size);
            let notional =
                math::notional_base(size, spec.contract_multiplier, mark).unwrap_or(Fixed::ZERO);
            let share = pool_remaining
                .checked_mul(notional)
                .and_then(|value| value.checked_div(total_notional))
                .unwrap_or(Fixed::ZERO);
            let take = share
                .min(self.position_margin(user, contract))
                .min(remaining);
            if take <= Fixed::ZERO {
                continue;
            }
            self.debit_margin(user, contract, quote, take, seq, &spec);
            self.accounts.entry(target_account).or_default().available += take;
            self.push_decision(DecisionRecord {
                decision_id: adl_decision_id(decision_id, user),
                order_id,
                user,
                contract,
                trigger_kind: TriggerKind::Adl,
                trigger_price: take,
                position_seq: self
                    .positions
                    .get(&(user, contract))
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

    fn position_margin(&self, user: UserId, contract: ContractId) -> Fixed {
        self.positions
            .get(&(user, contract))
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
    /// orders per contract is small; a per-position index is a later scale
    /// optimization, not a correctness requirement.
    /// Maintains the reduce-only open-volume index. `delta` is signed: a
    /// placement/confirmed increase is positive, a fill/terminal decrease is
    /// negative.
    fn adjust_reduce_reserved(
        &mut self,
        user: UserId,
        contract: ContractId,
        side: OrderSide,
        delta: Fixed,
    ) {
        if delta == Fixed::ZERO {
            return;
        }
        let key = (user, contract, side);
        let value = self.reduce_reserved.entry(key).or_insert(Fixed::ZERO);
        *value += delta;
        if *value <= Fixed::ZERO {
            self.reduce_reserved.remove(&key);
        }
    }

    fn reserved_reduce_volume(
        &self,
        user: UserId,
        contract: ContractId,
        side: OrderSide,
        exclude: OrderId,
    ) -> Fixed {
        let total = self
            .reduce_reserved
            .get(&(user, contract, side))
            .copied()
            .unwrap_or(Fixed::ZERO);
        // An amend excludes the order being changed, which is still counted in
        // the index until the new terms are confirmed.
        let excluded = self
            .orders
            .get(&exclude)
            .filter(|order| {
                order.reduce_only
                    && order.user == user
                    && order.contract == contract
                    && order.side == side
                    && !order.state.is_terminal()
            })
            .map_or(Fixed::ZERO, |order| order.open_volume());
        if total > excluded {
            total - excluded
        } else {
            Fixed::ZERO
        }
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
        contract: ContractId,
        quote: AssetId,
        take: Fixed,
        seq: u64,
        spec: &ContractSpec,
    ) {
        if take <= Fixed::ZERO {
            return;
        }
        let Some(position) = self.positions.get(&(user, contract)).copied() else {
            return;
        };
        let old_liq = position.liquidation_price;
        let new_margin = (position.margin - take).max(Fixed::ZERO);
        let margin = position.margin.min(take);
        self.user_held(user, quote).held -= margin;
        let liq = liquidation_price(position.entry_price, position.size, new_margin, spec);
        if let Some(updated) = self.positions.get_mut(&(user, contract)) {
            updated.margin = new_margin;
            updated.liquidation_price = liq;
            updated.updated_seq = seq;
        }
        self.update_risk_index(contract, user, old_liq, position.size, liq, position.size);
        if let Some(new_position) = self.positions.get(&(user, contract)).copied() {
            self.refresh_adl_position(contract, user, position, new_position);
        }
    }

    /// Apply the difference between the liquidation's actual fill PnL and the
    /// current-equity settlement. A surplus goes to the insurance pool; a
    /// shortfall is absorbed by the pool/ADL/socialized loss. The decision's
    /// mark (not the fill price) anchors ADL ranking and the socialized-loss
    /// notional so a narrow or gapping fill cannot change the risk snapshot.
    #[allow(clippy::too_many_arguments)]
    fn settle_liquidation_delta(
        &mut self,
        contract: ContractId,
        quote: AssetId,
        actual_pnl: Fixed,
        settlement_pnl: Fixed,
        price: Fixed,
        close_volume: Fixed,
        decision_id: DecisionId,
        order_id: OrderId,
        mark: Fixed,
        seq: u64,
    ) {
        let Some(spec) = self.contracts.get(&contract).cloned() else {
            return;
        };
        let fee = math::fee_base(
            close_volume,
            spec.contract_multiplier,
            price,
            spec.liquidation_fee_rate,
        )
        .unwrap_or(Fixed::ZERO);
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
                contract,
                quote,
                -delta,
                mark,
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
        marks: &[(ContractId, MarkPoint)],
        seq: u64,
    ) -> Result<DeliveryOutcome, DeliveryErrorCode> {
        if epoch <= self.mark_epoch {
            return Err(DeliveryErrorCode::StaleMark);
        }
        if marks
            .iter()
            .any(|(contract, _)| !self.contracts.contains_key(contract))
        {
            return Err(DeliveryErrorCode::UnknownContract);
        }
        for (contract, mark) in marks {
            let spec = self
                .contracts
                .get(contract)
                .ok_or(DeliveryErrorCode::UnknownContract)?;
            let Some(previous) = self.mark_checkpoint.get(contract) else {
                continue;
            };
            if mark.mark <= Fixed::ZERO
                || previous.mark <= Fixed::ZERO
                || spec.max_mark_deviation_bps == 0
            {
                continue;
            }
            if previous.timestamp_ms > 0
                && mark.timestamp_ms.saturating_sub(previous.timestamp_ms)
                    > MARK_DEVIATION_WINDOW_MS
            {
                continue;
            }
            let deviation_bps = (mark.mark - previous.mark)
                .abs()
                .raw()
                .saturating_mul(10_000)
                / previous.mark.raw();
            if deviation_bps > i128::from(spec.max_mark_deviation_bps) {
                return Err(DeliveryErrorCode::MarkDeviation);
            }
        }
        for (contract, mark) in marks {
            self.mark_checkpoint.insert(*contract, *mark);
        }
        self.mark_epoch = epoch;
        // A coarse checkpoint that moves the mark also sweeps resting
        // risk-increasing orders that are now outside the contract's price
        // band. Reduce-only orders are never swept: de-risking must remain
        // possible during a fast move. The dispatcher performs the engine
        // cancel and the ingestor confirms it, exactly like an API cancel.
        for (contract, mark) in marks {
            if mark.mark > Fixed::ZERO
                && let Some(indexed) = self.adl_index_mark.get(contract).copied()
                && indexed > Fixed::ZERO
            {
                let deviation =
                    (mark.mark - indexed).abs().raw().saturating_mul(10_000) / indexed.raw();
                if deviation > ADL_INDEX_REBUILD_BPS {
                    self.mark_adl_dirty(*contract);
                }
            }
            let Some(spec) = self.contracts.get(contract).cloned() else {
                continue;
            };
            if mark.mark <= Fixed::ZERO || spec.price_band_bps == 0 {
                continue;
            }
            let swept: Vec<OrderId> = self
                .orders
                .values()
                .filter(|order| {
                    order.contract == *contract
                        && order.user != BACKSTOP_USER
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
        Ok(DeliveryOutcome::MarkCheckpoint {
            epoch,
            contracts: marks.len() as u32,
        })
    }

    fn release_hold(&mut self, order: &OrderIntent) {
        let Some(hold) = self.holds.remove(&order.hold_id) else {
            return;
        };
        if hold.remaining <= Fixed::ZERO {
            return;
        }
        if order.user == BACKSTOP_USER
            && let Some(spec) = self.contracts.get(&order.contract)
        {
            // A canceled/expired backstop returns its unused margin to the
            // grouped insurance vault instead of leaving it stranded in the
            // synthetic backstop account.
            let pool = spec.insurance_pool;
            self.accounts
                .entry(AccountKey::insurance(pool, order.hold_asset))
                .or_default()
                .available += hold.remaining;
            if let Some(fund) = self.insurance_pools.get_mut(&pool) {
                fund.balance += hold.remaining;
            }
            self.user_held(order.user, order.hold_asset).held -= hold.remaining;
            return;
        }
        self.user_available(order.user, order.hold_asset).available += hold.remaining;
        self.user_held(order.user, order.hold_asset).held -= hold.remaining;
    }

    /// Move `amount` from the grouped insurance vault to the synthetic
    /// backstop account. The vault's account and read balance move together.
    fn take_insurance_for_backstop(&mut self, pool: u32, asset: AssetId, amount: Fixed) -> Fixed {
        if amount <= Fixed::ZERO {
            return Fixed::ZERO;
        }
        let account = self
            .accounts
            .get(&AccountKey::insurance(pool, asset))
            .map_or(Fixed::ZERO, |buckets| buckets.available);
        let fund = self
            .insurance_pools
            .get(&pool)
            .map_or(Fixed::ZERO, |fund| fund.balance);
        let take = amount.min(account).min(fund).max(Fixed::ZERO);
        if take <= Fixed::ZERO {
            return Fixed::ZERO;
        }
        self.accounts
            .entry(AccountKey::insurance(pool, asset))
            .or_default()
            .available -= take;
        if let Some(fund) = self.insurance_pools.get_mut(&pool) {
            fund.balance -= take;
        }
        self.user_available(BACKSTOP_USER, asset).available += take;
        take
    }

    fn floor_to_step(volume: Fixed, step: Fixed) -> Fixed {
        if volume <= Fixed::ZERO || step <= Fixed::ZERO {
            return Fixed::ZERO;
        }
        let steps = volume.raw() / step.raw();
        Fixed::from_raw(steps.saturating_mul(step.raw()))
    }

    fn ceil_to_step(volume: Fixed, step: Fixed) -> Fixed {
        if volume <= Fixed::ZERO || step <= Fixed::ZERO {
            return volume;
        }
        let steps = (volume.raw() + step.raw() - 1) / step.raw();
        Fixed::from_raw(steps.saturating_mul(step.raw()))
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

    fn record_seen_fill(&mut self, key: FillKey) {
        self.record_seen_fill_to(key, MAX_SEEN_FILLS);
    }

    fn record_seen_fill_to(&mut self, key: FillKey, limit: usize) {
        if self.seen_fills.insert(key) {
            self.seen_fill_order.push_back(key);
            while self.seen_fill_order.len() > limit {
                if let Some(old) = self.seen_fill_order.pop_front() {
                    self.seen_fills.remove(&old);
                }
            }
        }
    }

    fn push_outbox(&mut self, order_id: OrderId, kind: OutboxKind, state: OutboxState, seq: u64) {
        self.outbox_leases.remove(&(order_id, kind));
        if let Some(previous) = self.outbox.remove(&(order_id, kind)) {
            self.index_outbox_record(order_id, kind, previous.seq, OutboxState::Done);
        }
        self.outbox_seq = self.outbox_seq.saturating_add(1).max(seq);
        let record_seq = self.outbox_seq;
        self.outbox.insert(
            (order_id, kind),
            OutboxRecord {
                order_id,
                kind,
                state,
                attempts: 0,
                seq: record_seq,
            },
        );
        self.index_outbox_record(order_id, kind, record_seq, state);
    }

    fn mark_outbox(&mut self, order_id: OrderId, kind: OutboxKind, state: OutboxState) {
        let seq = if let Some(record) = self.outbox.get_mut(&(order_id, kind)) {
            record.state = state;
            Some(record.seq)
        } else {
            None
        };
        if let Some(seq) = seq {
            self.index_outbox_record(order_id, kind, seq, state);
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
        let mut contracts: Vec<_> = self
            .contracts
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .collect();
        contracts.sort_by_key(|(key, _)| *key);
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
        let mut settlements: Vec<_> = self
            .settlements
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .collect();
        settlements.sort_by_key(|(key, _)| *key);
        let mut settlement_records: Vec<_> = self
            .settlement_records
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .collect();
        settlement_records.sort_by_key(|(key, _)| *key);
        let mut settlement_cursor: Vec<_> = self
            .settlement_cursor
            .iter()
            .map(|(k, v)| (*k, *v))
            .collect();
        settlement_cursor.sort_by_key(|(key, _)| *key);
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
        let mut client_order_ids: Vec<_> = self
            .client_order_ids
            .iter()
            .map(|(order_id, client_order_id)| (*order_id, client_order_id.clone()))
            .collect();
        client_order_ids.sort_unstable_by_key(|(order_id, _)| *order_id);
        CanonicalState {
            accounts,
            holds,
            contracts,
            positions,
            orders,
            client_keys,
            sequence_orders,
            outbox,
            seen_transfers,
            seen_fills,
            engine_cursors,
            mark_checkpoint,
            settlements,
            settlement_records,
            settlement_cursor,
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
            terminal_watermark: self.terminal_watermark,
            client_order_ids,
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
        let mut canonical_seen = state.seen_fills;
        canonical_seen.sort_unstable();
        let skip = canonical_seen.len().saturating_sub(MAX_SEEN_FILLS);
        let mut seen_fills = FxHashSet::default();
        let mut seen_fill_order = VecDeque::new();
        for key in canonical_seen.into_iter().skip(skip) {
            seen_fills.insert(key);
            seen_fill_order.push_back(key);
        }
        let mut state = Self {
            accounts: state.accounts.into_iter().collect(),
            holds: state.holds.into_iter().collect(),
            contracts: state.contracts.into_iter().collect(),
            positions: state.positions.into_iter().collect(),
            reduce_reserved: FxHashMap::default(),
            user_positions: BTreeSet::new(),
            orders: state.orders.into_iter().collect(),
            client_keys: state.client_keys.into_iter().collect(),
            client_order_ids: state.client_order_ids.into_iter().collect(),
            conditionals: state.conditionals.into_iter().collect(),
            conditional_client_keys: state.conditional_client_keys.into_iter().collect(),
            conditional_index: FxHashMap::default(),
            user_conditionals: FxHashMap::default(),
            decisions,
            decision_queue,
            sequence_orders: state.sequence_orders.into_iter().collect(),
            bindings,
            binding_log,
            router_seq,
            target_status: state.target_status.into_iter().collect(),
            bridge_transfers: state.bridge_transfers.into_iter().collect(),
            bridge_pending: BTreeSet::new(),
            bridge_complete: BTreeSet::new(),
            bridge_failed: BTreeSet::new(),
            user_bridge_transfers: FxHashMap::default(),
            bridge_backing: state.bridge_backing.into_iter().collect(),
            outbox: state.outbox.into_iter().collect(),
            outbox_pending: FxHashMap::default(),
            outbox_leases: state.outbox_leases.into_iter().collect(),
            order_created: BTreeSet::new(),
            terminal_orders: BTreeSet::new(),
            terminal_conditionals: BTreeSet::new(),
            terminal_bridge_transfers: BTreeSet::new(),
            terminal_watermark: state.terminal_watermark,
            seen_transfers: state.seen_transfers.into_iter().collect(),
            seen_fills,
            seen_fill_order,
            engine_cursors: state.engine_cursors.into_iter().collect(),
            mark_checkpoint: state.mark_checkpoint.into_iter().collect(),
            settlements: state.settlements.into_iter().collect(),
            settlement_records: state.settlement_records.into_iter().collect(),
            settlement_cursor: state.settlement_cursor.into_iter().collect(),
            insurance_pools: state.insurance_pools.into_iter().collect(),
            open_interest: FxHashMap::default(),
            position_counts: FxHashMap::default(),
            contract_positions: FxHashMap::default(),
            risk_index: FxHashMap::default(),
            active_liquidations: FxHashMap::default(),
            active_adls: FxHashMap::default(),
            adl_index: FxHashMap::default(),
            adl_index_mark: FxHashMap::default(),
            adl_index_dirty: FxHashSet::default(),
            mark_epoch: state.mark_epoch,
            outbox_seq: state.outbox_seq,
            seq: state.seq,
        };
        // A v6 snapshot has no watermark and may retain every terminal record;
        // cap it before building the runtime indexes.
        state.trim_terminal_on_load();
        state.rebuild_derived();
        state
    }

    fn trim_terminal_on_load(&mut self) {
        self.terminal_orders = self
            .orders
            .iter()
            .filter(|(_, order)| order.state.is_terminal())
            .map(|(id, order)| (order.updated_seq, *id))
            .collect();
        self.prune_terminal_orders();
        self.terminal_conditionals = self
            .conditionals
            .iter()
            .filter(|(_, conditional)| conditional.state != ConditionalState::Pending)
            .map(|(id, conditional)| (conditional.updated_seq, *id))
            .collect();
        self.prune_terminal_conditionals();
        self.terminal_bridge_transfers = self
            .bridge_transfers
            .values()
            .filter(|transfer| transfer.state.is_terminal())
            .map(|transfer| (transfer.updated_seq, transfer.transfer_id))
            .collect();
        self.prune_terminal_bridge_transfers();
    }

    fn record_terminal_order(&mut self, order_id: OrderId) {
        let Some(order) = self.orders.get(&order_id) else {
            return;
        };
        if !order.state.is_terminal() {
            return;
        }
        self.terminal_orders.insert((order.updated_seq, order_id));
        self.prune_terminal_orders();
    }

    fn prune_terminal_orders(&mut self) {
        self.prune_terminal_orders_to(MAX_TERMINAL_ORDERS);
    }

    fn prune_terminal_orders_to(&mut self, limit: usize) {
        while self.terminal_orders.len() > limit {
            let Some((seq, order_id)) = self.terminal_orders.pop_first() else {
                break;
            };
            self.terminal_watermark = self.terminal_watermark.max(seq);
            self.remove_order(order_id);
        }
    }

    fn insert_order(&mut self, order: OrderIntent) {
        self.order_created.insert((order.created_seq, order.id));
        self.orders.insert(order.id, order);
    }

    fn remove_order(&mut self, order_id: OrderId) {
        let Some(order) = self.orders.get(&order_id).copied() else {
            return;
        };
        self.order_created.remove(&(order.created_seq, order_id));
        for kind in [OutboxKind::Submit, OutboxKind::Cancel, OutboxKind::Amend] {
            if let Some(record) = self.outbox.remove(&(order_id, kind)) {
                self.index_outbox_record(order_id, kind, record.seq, OutboxState::Done);
            }
            self.outbox_leases.remove(&(order_id, kind));
        }
        self.orders.remove(&order_id);
        self.client_order_ids.remove(&order_id);
        self.terminal_orders.remove(&(order.updated_seq, order_id));
        if self.client_keys.get(&(order.user, order.client_key)) == Some(&order_id) {
            self.client_keys.remove(&(order.user, order.client_key));
        }
        if let Some(sequence) = order.engine_sequence {
            let target = self
                .contracts
                .get(&order.contract)
                .map_or(order.contract as TargetId, |spec| spec.target);
            if self.sequence_orders.get(&(target, sequence)) == Some(&order_id) {
                self.sequence_orders.remove(&(target, sequence));
            }
        }
        if self.active_liquidations.get(&(order.user, order.contract)) == Some(&order_id) {
            self.active_liquidations
                .remove(&(order.user, order.contract));
        }
        if self.active_adls.get(&(order.user, order.contract)) == Some(&order_id) {
            self.active_adls.remove(&(order.user, order.contract));
        }
        if self.conditionals.contains_key(&order_id) {
            self.remove_conditional(order_id);
        }
    }

    fn record_terminal_conditional(&mut self, order_id: OrderId) {
        let Some(conditional) = self.conditionals.get(&order_id) else {
            return;
        };
        if conditional.state == ConditionalState::Pending {
            return;
        }
        self.terminal_conditionals
            .insert((conditional.updated_seq, order_id));
        self.prune_terminal_conditionals();
    }

    fn prune_terminal_conditionals(&mut self) {
        self.prune_terminal_conditionals_to(MAX_TERMINAL_CONDITIONALS);
    }

    fn prune_terminal_conditionals_to(&mut self, limit: usize) {
        while self.terminal_conditionals.len() > limit {
            let Some((_, order_id)) = self.terminal_conditionals.pop_first() else {
                break;
            };
            self.remove_conditional(order_id);
        }
    }

    fn remove_conditional(&mut self, order_id: OrderId) {
        let Some(conditional) = self.conditionals.remove(&order_id) else {
            return;
        };
        self.terminal_conditionals
            .remove(&(conditional.updated_seq, order_id));
        if let Some(ids) = self.user_conditionals.get_mut(&conditional.user) {
            ids.remove(&(conditional.created_seq, order_id));
            if ids.is_empty() {
                self.user_conditionals.remove(&conditional.user);
            }
        }
        if self
            .conditional_client_keys
            .get(&(conditional.user, conditional.client_key))
            == Some(&order_id)
        {
            self.conditional_client_keys
                .remove(&(conditional.user, conditional.client_key));
        }
        self.remove_conditional_index(&conditional);
    }

    fn record_terminal_bridge_transfer(&mut self, transfer_id: TransferId) {
        let Some(transfer) = self.bridge_transfers.get(&transfer_id) else {
            return;
        };
        if !transfer.state.is_terminal() {
            return;
        }
        let key = (transfer.created_ms, transfer_id);
        let state = transfer.state;
        let updated_seq = transfer.updated_seq;
        self.bridge_pending.remove(&key);
        match state {
            BridgeState::Complete => {
                self.bridge_complete.insert(key);
            }
            BridgeState::Failed => {
                self.bridge_failed.insert(key);
            }
            _ => {}
        }
        self.terminal_bridge_transfers
            .insert((updated_seq, transfer_id));
        self.prune_terminal_bridge_transfers();
    }

    fn prune_terminal_bridge_transfers(&mut self) {
        self.prune_terminal_bridge_transfers_to(MAX_TERMINAL_BRIDGE_TRANSFERS);
    }

    fn prune_terminal_bridge_transfers_to(&mut self, limit: usize) {
        while self.terminal_bridge_transfers.len() > limit {
            let Some((_, transfer_id)) = self.terminal_bridge_transfers.pop_first() else {
                break;
            };
            self.remove_bridge_transfer(transfer_id);
        }
    }

    fn remove_bridge_transfer(&mut self, transfer_id: TransferId) {
        let Some(transfer) = self.bridge_transfers.remove(&transfer_id) else {
            return;
        };
        self.bridge_pending
            .remove(&(transfer.created_ms, transfer_id));
        self.bridge_complete
            .remove(&(transfer.created_ms, transfer_id));
        self.bridge_failed
            .remove(&(transfer.created_ms, transfer_id));
        if let Some(ids) = self.user_bridge_transfers.get_mut(&transfer.user) {
            ids.remove(&(transfer.created_ms, transfer_id));
            if ids.is_empty() {
                self.user_bridge_transfers.remove(&transfer.user);
            }
        }
        self.terminal_bridge_transfers
            .remove(&(transfer.updated_seq, transfer_id));
    }

    fn rebuild_derived(&mut self) {
        self.bridge_pending.clear();
        self.bridge_complete.clear();
        self.bridge_failed.clear();
        for transfer in self.bridge_transfers.values() {
            match transfer.state {
                BridgeState::Complete => {
                    self.bridge_complete
                        .insert((transfer.created_ms, transfer.transfer_id));
                }
                BridgeState::Failed => {
                    self.bridge_failed
                        .insert((transfer.created_ms, transfer.transfer_id));
                }
                _ => {
                    self.bridge_pending
                        .insert((transfer.created_ms, transfer.transfer_id));
                }
            }
        }
        self.order_created.clear();
        for order in self.orders.values() {
            self.order_created.insert((order.created_seq, order.id));
        }
        self.open_interest.clear();
        self.position_counts.clear();
        self.contract_positions.clear();
        self.user_positions.clear();
        self.reduce_reserved.clear();
        self.outbox_pending.clear();
        self.risk_index.clear();
        self.conditional_index.clear();
        self.user_conditionals.clear();
        self.user_bridge_transfers.clear();
        self.active_liquidations.clear();
        self.active_adls.clear();
        self.adl_index.clear();
        self.adl_index_mark.clear();
        self.adl_index_dirty.clear();
        for contract in self.contracts.keys() {
            self.adl_index_dirty.insert(*contract);
        }
        for order in self.orders.values() {
            if order.state.is_terminal() {
                continue;
            }
            if order.reduce_only {
                *self
                    .reduce_reserved
                    .entry((order.user, order.contract, order.side))
                    .or_default() += order.open_volume();
            }
            if let Some(decision_id) = order.decision_id
                && let Some(decision) = self.decisions.get(&decision_id)
            {
                match decision.trigger_kind {
                    TriggerKind::Liquidate => {
                        self.active_liquidations
                            .insert((order.user, order.contract), order.id);
                    }
                    TriggerKind::Adl => {
                        self.active_adls
                            .insert((order.user, order.contract), order.id);
                    }
                    TriggerKind::TakeProfit | TriggerKind::StopLoss => {}
                }
            }
        }
        for conditional in self.conditionals.values() {
            self.user_conditionals
                .entry(conditional.user)
                .or_default()
                .insert((conditional.created_seq, conditional.id));
            if conditional.state == ConditionalState::Pending {
                self.conditional_index
                    .entry(conditional.contract)
                    .or_default()
                    .insert(TriggerKey::new(conditional));
            }
        }
        for transfer in self.bridge_transfers.values() {
            self.user_bridge_transfers
                .entry(transfer.user)
                .or_default()
                .insert((transfer.created_ms, transfer.transfer_id));
        }
        for ((user, contract), position) in &self.positions {
            self.user_positions.insert((*user, *contract));
            if position.size == Fixed::ZERO {
                continue;
            }
            *self.open_interest.entry(*contract).or_insert(Fixed::ZERO) += position.size.abs();
            *self.position_counts.entry(*contract).or_insert(0) += 1;
            self.contract_positions
                .entry(*contract)
                .or_default()
                .insert(*user);
            if position.liquidation_price > Fixed::ZERO {
                self.risk_index.entry(*contract).or_default().insert(
                    position.liquidation_price,
                    position.size,
                    *user,
                );
            }
        }
        for ((order_id, kind), record) in &self.outbox {
            if record.state == OutboxState::Pending
                && let Some(target) = self.outbox_target(*order_id)
            {
                self.outbox_pending
                    .entry(target)
                    .or_default()
                    .insert((record.seq, *order_id, *kind));
            }
        }
    }

    fn mark_adl_dirty(&mut self, contract: ContractId) {
        self.adl_index_dirty.insert(contract);
    }

    /// Rebuild the profitable-position index for one mark when a position,
    /// position or mark changed. The index is derived and never
    /// serialized; a lazy first use after restart pays one O(positions) pass.
    fn ensure_adl_index(&mut self, contract: ContractId, mark: Fixed) {
        // The index is ranked at a coarse mark (the last checkpoint, or the
        // first auction mark when there is none). A fresh live mark does not
        // rebuild it; selection re-checks profitability at the live mark. This
        // keeps a per-second mark tick from turning every auction into an
        // O(positions) scan.
        if self.adl_index_mark.contains_key(&contract)
            && !self.adl_index_dirty.contains(&contract)
            && self.adl_index.contains_key(&(contract, OrderSide::Buy))
            && self.adl_index.contains_key(&(contract, OrderSide::Sell))
        {
            return;
        }
        let mut longs = BTreeSet::new();
        let mut shorts = BTreeSet::new();
        for ((user, position_contract), position) in &self.positions {
            if *position_contract != contract || !position.is_open() || *user == BACKSTOP_USER {
                continue;
            }
            let Some(risk) = self.position_risk(*user, contract, mark) else {
                continue;
            };
            if risk.unrealized_pnl > Fixed::ZERO
                && risk.margin > Fixed::ZERO
                && risk.adl_rank > Fixed::ZERO
            {
                if position.size.raw() > 0 {
                    longs.insert((risk.adl_rank, *user));
                } else {
                    shorts.insert((risk.adl_rank, *user));
                }
            }
        }
        self.adl_index.insert((contract, OrderSide::Buy), longs);
        self.adl_index.insert((contract, OrderSide::Sell), shorts);
        self.adl_index_mark.insert(contract, mark);
        self.adl_index_dirty.remove(&contract);
    }

    fn adl_entry(&self, position: &Position, mark: Fixed) -> Option<(OrderSide, Fixed)> {
        if !position.is_open() || position.user == BACKSTOP_USER || position.margin <= Fixed::ZERO {
            return None;
        }
        let spec = self.contracts.get(&position.contract)?;
        let unrealized = math::unrealized_pnl(
            position.size,
            position.entry_price,
            mark,
            spec.contract_multiplier,
        )
        .unwrap_or(Fixed::ZERO);
        if unrealized <= Fixed::ZERO {
            return None;
        }
        let side = if position.size.raw() > 0 {
            OrderSide::Buy
        } else {
            OrderSide::Sell
        };
        Some((side, unrealized / position.margin))
    }

    /// Keep the ADL index accurate after a position/margin change without a
    /// full rebuild. If the index is not warm or the mark changed, leave it
    /// dirty for the next auction to rebuild once.
    fn refresh_adl_position(
        &mut self,
        contract: ContractId,
        user: UserId,
        old: Position,
        new: Position,
    ) {
        let Some(&mark) = self.adl_index_mark.get(&contract) else {
            return;
        };
        if self.adl_index_dirty.contains(&contract) {
            return;
        }
        let old_entry = self.adl_entry(&old, mark);
        let new_entry = self.adl_entry(&new, mark);
        if let Some((side, rank)) = old_entry
            && let Some(set) = self.adl_index.get_mut(&(contract, side))
        {
            set.remove(&(rank, user));
        }
        if let Some((side, rank)) = new_entry
            && let Some(set) = self.adl_index.get_mut(&(contract, side))
        {
            set.insert((rank, user));
        }
    }

    /// Non-terminal engine-order ADL/backstop orders for the risk worker's
    /// stale-order sweep.
    pub fn risk_orders(&self, contract: ContractId, limit: usize) -> Vec<OrderIntent> {
        let mut rows: Vec<OrderIntent> = self
            .orders
            .values()
            .filter(|order| order.contract == contract && !order.state.is_terminal())
            .filter(|order| {
                order.decision_id.is_some_and(|decision_id| {
                    self.decisions
                        .get(&decision_id)
                        .is_some_and(|decision| decision.trigger_kind == TriggerKind::Adl)
                })
            })
            .cloned()
            .collect();
        rows.sort_by_key(|order| order.id);
        rows.truncate(limit.clamp(1, 4096));
        rows
    }

    /// Warm the derived ADL index for one mark. A worker can call this after a
    /// restart so its first liquidation does not pay the O(positions) rebuild.
    pub fn warm_adl_index(&mut self, contract: ContractId, mark: Fixed) {
        self.mark_adl_dirty(contract);
        self.ensure_adl_index(contract, mark);
    }

    pub fn state_hash(&self) -> [u8; 32] {
        let bytes = postcard::to_allocvec(&self.canonical()).expect("canonical state encodes");
        *blake3::hash(&bytes).as_bytes()
    }

    pub fn validate(&self) -> Result<(), String> {
        // Every asset's accounts must sum to zero. The external account is the
        // normal negative offset for collateral credited into the delivery ledger.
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
        for ((user, contract), position) in &self.positions {
            if position.margin < Fixed::ZERO {
                return Err(format!("negative position margin for user {user}"));
            }
            if position.margin == Fixed::ZERO {
                continue;
            }
            let Some(spec) = self.contracts.get(contract) else {
                return Err(format!("position for missing contract {contract}"));
            };
            *claims
                .entry((*user, spec.base_asset))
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
            if !self.order_created.contains(&(order.created_seq, *order_id)) {
                return Err(format!("order {order_id} missing from created index"));
            }
            if let Some(client_order_id) = self.client_order_ids.get(order_id)
                && (client_order_id.is_empty() || client_order_id.len() > 128)
            {
                return Err(format!("invalid client order id for order {order_id}"));
            }
            if order.open_volume() > Fixed::ZERO
                && order.state.is_terminal()
                && order.hold_amount > Fixed::ZERO
            {
                // The hold may be released on terminal; not an error.
            }
        }
        if self.order_created.len() != self.orders.len() {
            return Err("order created index length mismatch".to_string());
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
            let key = (transfer.created_ms, *transfer_id);
            let queued = self.bridge_pending.contains(&key);
            if queued != transfer.is_pending() {
                return Err(format!(
                    "bridge transfer {transfer_id} pending queue mismatch"
                ));
            }
            if self.bridge_complete.contains(&key) != (transfer.state == BridgeState::Complete) {
                return Err(format!(
                    "bridge transfer {transfer_id} complete index mismatch"
                ));
            }
            if self.bridge_failed.contains(&key) != (transfer.state == BridgeState::Failed) {
                return Err(format!(
                    "bridge transfer {transfer_id} failed index mismatch"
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
        for (contract, settlement) in &self.settlements {
            if settlement.contract != *contract || settlement.settlement_price <= Fixed::ZERO {
                return Err(format!("invalid settlement for contract {contract}"));
            }
            if let Some(spec) = self.contracts.get(contract)
                && matches!(
                    spec.status,
                    DeliveryContractStatus::Settled | DeliveryContractStatus::Delisted
                )
                && self
                    .positions
                    .values()
                    .any(|position| position.contract == *contract && position.is_open())
            {
                return Err(format!(
                    "contract {contract} is settled with open positions remaining"
                ));
            }
        }
        for ((contract, user), record) in &self.settlement_records {
            if record.contract != *contract || record.user != *user {
                return Err(format!(
                    "settlement record key ({contract},{user}) disagrees with payload"
                ));
            }
            if self.positions.contains_key(&(*user, *contract)) {
                return Err(format!(
                    "settled user {user} still has a position in contract {contract}"
                ));
            }
            if record.shortfall < Fixed::ZERO || record.settlement_fee < Fixed::ZERO {
                return Err(format!(
                    "negative settlement fee/shortfall for user {user} contract {contract}"
                ));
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

/// Delivery ingestion resolves an engine sequence to one order and applies fills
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
    spec: &ContractSpec,
) -> Result<(), DeliveryErrorCode> {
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
        return Err(DeliveryErrorCode::InvalidOrder);
    }
    Ok(())
}

fn liquidation_price(entry: Fixed, size: Fixed, margin: Fixed, spec: &ContractSpec) -> Fixed {
    if size == Fixed::ZERO || entry <= Fixed::ZERO {
        return Fixed::ZERO;
    }
    if margin <= Fixed::ZERO {
        return entry;
    }
    let Some(tier) = spec.tier_for(size, entry) else {
        return Fixed::ZERO;
    };
    math::liquidation_price(size, entry, margin, tier, spec.contract_multiplier)
        .unwrap_or(Fixed::ZERO)
}

#[cfg(test)]
mod tests;
