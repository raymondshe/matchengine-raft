//! Deterministic in-memory options-ledger state.
//!
//! The options ledger is a double-entry collateral ledger plus the
//! authoritative contract/position/order/outbox state. A user's
//! available/held settlement-asset buckets live here; spot balances stay in the
//! spot ledger and move only through the idempotent collateral bridge.
//!
//! Hot apply uses `FxHashMap`; snapshots use a sorted canonical representation.
//! Pricing and the stress surface are computed off-ledger. The ledger stores
//! the latest replicated [`OptionRiskCheckpoint`] and uses it to validate and
//! size short margin; `apply` never evaluates Black-Scholes.
//!
//! Premium accounting: a buy fill debits premium from the buyer's hold, a sell
//! fill credits premium to the seller, and an expiry settlement moves intrinsic
//! value against the clearing boundary. Short positions additionally carry a
//! margin claim that is released when the position closes or settles.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::BinaryHeap;
use std::collections::VecDeque;

use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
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
use crate::types::BridgeTransferView;
use crate::types::ClientKey;
use crate::types::ContractId;
use crate::types::ContractStatus;
use crate::types::DecisionId;
use crate::types::ExpirySettlement;
use crate::types::FillKey;
use crate::types::HoldId;
use crate::types::INSURANCE_REF_NAMESPACE;
use crate::types::InsuranceFund;
use crate::types::MarginMode;
use crate::types::OptionAccountRisk;
use crate::types::OptionCommand;
use crate::types::OptionContractSpec;
use crate::types::OptionErrorCode;
use crate::types::OptionEvent;
use crate::types::OptionEventKind;
use crate::types::OptionFillRecord;
use crate::types::OptionLiquidation;
use crate::types::OptionLiquidity;
use crate::types::OptionMarginQuote;
use crate::types::OptionMark;
use crate::types::OptionOutcome;
use crate::types::OptionPosition;
use crate::types::OptionPositionPage;
use crate::types::OptionPositionState;
use crate::types::OptionPositionView;
use crate::types::OptionResponse;
use crate::types::OptionRiskCheckpoint;
use crate::types::OptionRiskPolicy;
use crate::types::OptionRiskView;
use crate::types::OptionSettlement;
use crate::types::OptionStats;
use crate::types::OptionUserEvent;
use crate::types::OptionUserEventKind;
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
use crate::types::RISK_EPOCH_ACCEPT_WINDOW;
use crate::types::TargetId;
use crate::types::TargetStatus;
use crate::types::TransferId;
use crate::types::TransferRecord;
use crate::types::UnderlyingId;
use crate::types::UserId;
use crate::types::UserOverviewView;
use crate::types::UserStateView;
use crate::types::bridge_next;
use crate::types::option_trade_id;

/// Retained terminal orders before the oldest are pruned. Terminal orders stay
/// resolvable for reads; the cap bounds snapshot size.
pub const TERMINAL_ORDER_LIMIT: usize = 100_000;
/// Retained terminal bridge transfers.
pub const TERMINAL_BRIDGE_LIMIT: usize = 10_000;
/// Retained fill dedupe keys. A key older than this window is assumed applied.
pub const SEEN_FILL_LIMIT: usize = 1_000_000;
/// Retained replicated fill records for history reads. Oldest by
/// `(log_index, ordinal, order_id)` are pruned first.
pub const FILL_RECORD_LIMIT: usize = 200_000;
/// Retained contract specs. A multi-year daily chain must not grow without
/// bound; only terminal (`Settled`/`Delisted`) contracts are pruned.
pub const TERMINAL_CONTRACT_LIMIT: usize = 10_000;
/// Retained per-user settlement records. The oldest `(contract, user)` keys are
/// pruned first; deterministic and independent of insertion order.
pub const SETTLEMENT_RECORD_LIMIT: usize = 500_000;
/// Retained margin adjustment decisions, oldest decision id first.
pub const MARGIN_DECISION_LIMIT: usize = 100_000;
/// Retained forced-liquidation decisions, oldest decision id first.
pub const LIQUIDATION_DECISION_LIMIT: usize = 100_000;
/// Retained idempotency records for collateral credits/debits, oldest first.
pub const TRANSFER_RECORD_LIMIT: usize = 100_000;
/// Retained insurance pools. Pools with a zero balance and no live contract are
/// removed as contracts retire; this is the hard ceiling.
pub const INSURANCE_POOL_LIMIT: usize = 1_024;

/// One terminal row exported before the retention caps remove it (#56/R3).
/// The state machine appends these to `--archive-dir` when configured; the
/// buffer itself is never serialized and never affects the state hash.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ArchiveRecord {
    Contract {
        spec: OptionContractSpec,
    },
    Settlement {
        settlement: ExpirySettlement,
    },
    SettlementRecord {
        record: OptionSettlement,
    },
    MarginDecision {
        decision: MarginAdjustment,
    },
    LiquidationDecision {
        decision: OptionLiquidation,
    },
    Transfer {
        id: TransferId,
        record: TransferRecord,
    },
    Order {
        order: Box<OrderIntent>,
    },
}

/// One side of the double-entry collateral ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum AccountKey {
    User(UserId, AssetId),
    /// The external boundary: deposits and withdrawals cross here.
    External(AssetId),
    /// Collected trading, exercise and settlement fees.
    Fee(AssetId),
    /// Platform counterparty for cash settlement and unmatched fills.
    Clearing(AssetId),
    /// A grouped insurance pool.
    Insurance(u32, AssetId),
}

impl AccountKey {
    pub const fn user(user: UserId, asset: AssetId) -> Self {
        Self::User(user, asset)
    }

    pub const fn external(asset: AssetId) -> Self {
        Self::External(asset)
    }

    pub const fn fee(asset: AssetId) -> Self {
        Self::Fee(asset)
    }

    pub const fn clearing(asset: AssetId) -> Self {
        Self::Clearing(asset)
    }

    pub const fn insurance(pool: u32, asset: AssetId) -> Self {
        Self::Insurance(pool, asset)
    }

    pub const fn asset(self) -> AssetId {
        match self {
            Self::User(_, asset)
            | Self::External(asset)
            | Self::Fee(asset)
            | Self::Clearing(asset)
            | Self::Insurance(_, asset) => asset,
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
    pub account: AccountKey,
    pub available: Fixed,
    pub held: Fixed,
}

impl Buckets {
    pub fn total(self) -> Fixed {
        self.available + self.held
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    pub id: HoldId,
    pub user: UserId,
    pub asset: AssetId,
    pub amount: Fixed,
}

/// One replicated margin adjustment decision. `AdjustOptionMargin` is
/// idempotent by `decision_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarginAdjustment {
    pub decision_id: DecisionId,
    pub user: UserId,
    pub contract: ContractId,
    pub target_margin: Fixed,
    pub risk_epoch: u64,
    pub seq: u64,
}

type FillRecordKey = (u64, u32, OrderId);
type UserContractFillIndex = FxHashMap<(UserId, ContractId), BTreeSet<FillRecordKey>>;

/// The option ledger's in-memory state. Clones are full copies and are used by
/// snapshot encoding; `apply` mutates in place.
#[derive(Debug, Clone, Default)]
pub struct OptionState {
    accounts: BTreeMap<AccountKey, Buckets>,
    holds: FxHashMap<HoldId, Hold>,
    contracts: BTreeMap<ContractId, OptionContractSpec>,
    risk_policies: FxHashMap<u32, OptionRiskPolicy>,
    risk_checkpoints: FxHashMap<u32, OptionRiskCheckpoint>,
    positions: FxHashMap<(UserId, ContractId), OptionPosition>,
    /// Derived `(user, contract)` index for per-user position reads. Rebuilt
    /// from `positions` on load and never serialized.
    user_positions: BTreeSet<(UserId, ContractId)>,
    /// Derived `(contract, user)` index for contract-scoped risk reads. Rebuilt
    /// from `positions` on load and never serialized.
    contract_positions: BTreeSet<(ContractId, UserId)>,
    /// Derived per-contract open interest `(contract multiplier volume, open
    /// position count)`. Maintained on position changes and rebuilt on load.
    contract_open: FxHashMap<ContractId, (Fixed, u64)>,
    /// Open volume promised to non-terminal reduce-only orders, keyed by
    /// `(user, contract, side)`. Derived from `orders`.
    reduce_reserved: FxHashMap<(UserId, ContractId, OrderSide), Fixed>,
    orders: FxHashMap<OrderId, OrderIntent>,
    client_keys: FxHashMap<(UserId, ClientKey), OrderId>,
    /// Durable `order_id -> original clientOrderId` mapping (snapshot v4).
    client_order_ids: FxHashMap<OrderId, String>,
    /// Replicated user-side fill history (snapshot v5), keyed by
    /// `(log_index, ordinal, order_id)` for deterministic order/pruning.
    fill_records: BTreeMap<FillRecordKey, OptionFillRecord>,
    /// Derived per-(user, contract) newest-first fill index. Rebuilt from
    /// `fill_records` on load and never serialized.
    user_contract_fills: UserContractFillIndex,
    /// Derived newest-first per-user orders: `(created_seq, order_id)`. Rebuilt
    /// from `orders` on load and never serialized.
    user_orders: FxHashMap<UserId, BTreeSet<(u64, OrderId)>>,
    /// Derived per-contract orders: `(created_seq, order_id)`. Rebuilt from
    /// `orders` on load and never serialized.
    contract_orders: FxHashMap<ContractId, BTreeSet<(u64, OrderId)>>,
    /// Derived per-contract non-terminal orders: `(created_seq, order_id)`.
    contract_open_orders: FxHashMap<ContractId, BTreeSet<(u64, OrderId)>>,
    /// Derived per-user non-terminal orders: `(created_seq, order_id)`.
    user_open_orders: FxHashMap<UserId, BTreeSet<(u64, OrderId)>>,
    /// Derived global newest-first orders: `(created_seq, order_id)`. Backs the
    /// status console page without a collect/sort of every order.
    orders_recent: BTreeSet<(u64, OrderId)>,
    /// Derived `(target, engine sequence)` index, rebuilt on load.
    sequence_orders: FxHashMap<(TargetId, u64), OrderId>,
    outbox: FxHashMap<(OrderId, OutboxKind), OutboxRecord>,
    outbox_leases: FxHashMap<(OrderId, OutboxKind), OutboxLease>,
    /// Derived per-target pending index: `(created_seq, order, kind)`.
    outbox_index: FxHashMap<TargetId, BTreeSet<(u64, OrderId, OutboxKind)>>,
    /// Derived global pending outbox index, oldest first. The no-target page
    /// and claim path iterate this instead of sorting the whole map.
    outbox_pending: BTreeSet<(u64, OrderId, OutboxKind)>,
    target_status: FxHashMap<TargetId, TargetStatus>,
    engine_cursors: FxHashMap<(TargetId, u64), EventId>,
    seen_fills: FxHashSet<FillKey>,
    seen_fill_order: VecDeque<FillKey>,
    insurance: FxHashMap<u32, InsuranceFund>,
    settlements: BTreeMap<ContractId, ExpirySettlement>,
    settlement_records: BTreeMap<(ContractId, UserId), OptionSettlement>,
    /// Derived per-contract settlement paging cursor: the last user written.
    settlement_cursor: FxHashMap<ContractId, UserId>,
    margin_decisions: BTreeMap<DecisionId, MarginAdjustment>,
    /// Frozen forced-close decisions, idempotent by decision id.
    liquidation_decisions: BTreeMap<DecisionId, OptionLiquidation>,
    /// Derived per-contract decision indexes for terminal pruning.
    margin_by_contract: FxHashMap<ContractId, BTreeSet<DecisionId>>,
    liquidation_by_contract: FxHashMap<ContractId, BTreeSet<DecisionId>>,
    /// Derived newest-first per-user liquidations: `(created_seq, decision_id)`.
    liquidation_by_user: FxHashMap<UserId, BTreeSet<(u64, DecisionId)>>,
    bridge_transfers: FxHashMap<TransferId, BridgeTransfer>,
    bridge_backing: FxHashMap<AssetId, BridgeBacking>,
    /// Idempotency records for `CreditCollateral`/`DebitCollateral` and
    /// insurance funding, keyed by transfer id.
    transfers: BTreeMap<TransferId, TransferRecord>,
    /// Derived newest-first per-user bridge transfers: `(created_ms, id)`.
    bridge_by_user: FxHashMap<UserId, BTreeSet<(u64, TransferId)>>,
    /// Derived pending bridge transfers: `(created_ms, id)`.
    bridge_pending: BTreeSet<(u64, TransferId)>,
    /// Derived retained terminal bridge transfer counters.
    bridge_complete_count: u64,
    bridge_failed_count: u64,
    /// Derived user collateral liability per asset (`available + held`).
    asset_liability: FxHashMap<AssetId, Fixed>,
    /// Derived per-user settlement rows, ordered by contract. Rebuilt on load.
    settlements_by_user: FxHashMap<UserId, BTreeSet<ContractId>>,
    /// Terminal bridge retention, oldest first.
    bridge_terminal: VecDeque<TransferId>,
    /// Terminal order retention, oldest first.
    terminal_orders: VecDeque<OrderId>,
    /// Derived membership set for `terminal_orders`, so recording a terminal
    /// order does not scan the whole retention deque.
    terminal_order_set: FxHashSet<OrderId>,
    /// Reduce-only fills whose quantity exceeded the remaining position.
    /// Not serialized: a derived counter that resets on snapshot load.
    reduce_only_excess_fills: u64,
    /// Risk-checkpoint marks ignored because the contract is unknown or
    /// terminal. Not serialized.
    ignored_marks: u64,
    /// Terminal rows removed by the caps since the last drain. Not serialized;
    /// the state machine appends them to the archive sink.
    pruned_archive: Vec<ArchiveRecord>,
    /// User-scoped changes derived from the current applied command. Not
    /// serialized and not part of the replicated state: the state machine
    /// drains it after each applied entry and publishes a local feed.
    user_events: Vec<OptionUserEvent>,
    seq: u64,
}

impl OptionState {
    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn stats(&self) -> OptionStats {
        let mut contracts_trading = 0u64;
        let mut contracts_close_only = 0u64;
        let mut contracts_expired = 0u64;
        let mut contracts_settled = 0u64;
        for contract in self.contracts.values() {
            match contract.status {
                ContractStatus::Trading => contracts_trading += 1,
                ContractStatus::CloseOnly => contracts_close_only += 1,
                ContractStatus::ExpiryHalt | ContractStatus::Settling => contracts_expired += 1,
                ContractStatus::Settled | ContractStatus::Delisted => contracts_settled += 1,
                ContractStatus::Draft | ContractStatus::Listed => {}
            }
        }
        OptionStats {
            accounts: self.accounts.len() as u64,
            holds: self.holds.len() as u64,
            contracts: self.contracts.len() as u64,
            contracts_trading,
            contracts_close_only,
            contracts_expired,
            contracts_settled,
            positions: self.positions.len() as u64,
            orders: self.orders.len() as u64,
            pending_outbox: self.outbox_pending.len() as u64,
            outbox_leases: self.outbox_leases.len() as u64,
            insurance_pools: self.insurance.len() as u64,
            settlements: self.settlements.len() as u64,
            settlement_records: self.settlement_records.len() as u64,
            margin_decisions: self.margin_decisions.len() as u64,
            liquidations: self.liquidation_decisions.len() as u64,
            transfers: self.transfers.len() as u64,
            bridge_pending: self.bridge_pending.len() as u64,
            bridge_complete: self.bridge_complete_count,
            bridge_failed: self.bridge_failed_count,
            reduce_only_excess_fills: self.reduce_only_excess_fills,
            ignored_marks: self.ignored_marks,
            seq: self.seq,
        }
    }

    pub fn account_view(&self, user: UserId, asset: AssetId) -> AccountView {
        let buckets = self
            .accounts
            .get(&AccountKey::user(user, asset))
            .copied()
            .unwrap_or_default();
        AccountView {
            available: buckets.available,
            held: buckets.held,
            seq: self.seq,
        }
    }

    pub fn available(&self, user: UserId, asset: AssetId) -> Fixed {
        self.accounts
            .get(&AccountKey::user(user, asset))
            .map_or(Fixed::ZERO, |buckets| buckets.available)
    }

    pub fn held(&self, user: UserId, asset: AssetId) -> Fixed {
        self.accounts
            .get(&AccountKey::user(user, asset))
            .map_or(Fixed::ZERO, |buckets| buckets.held)
    }

    pub fn contract(&self, contract: ContractId) -> Option<OptionContractSpec> {
        self.contracts.get(&contract).cloned()
    }

    pub fn risk_policy(&self, underlying: u32) -> Option<OptionRiskPolicy> {
        self.risk_policies.get(&underlying).cloned()
    }

    pub fn risk_checkpoint(&self, underlying: u32) -> Option<OptionRiskCheckpoint> {
        self.risk_checkpoints.get(&underlying).cloned()
    }

    pub fn mark_view(&self, contract: ContractId) -> Option<OptionMark> {
        let spec = self.contracts.get(&contract)?;
        self.risk_checkpoints
            .get(&spec.underlying_id)
            .and_then(|checkpoint| checkpoint.mark(contract))
    }

    pub fn insurance_view(&self, pool: u32) -> Option<InsuranceFund> {
        self.insurance.get(&pool).copied()
    }

    pub fn settlement(&self, contract: ContractId) -> Option<ExpirySettlement> {
        self.settlements.get(&contract).cloned()
    }

    /// Immutable expiry settlement records for the read-only console/operator
    /// projection (#53d). The map already keeps one record per contract.
    pub fn settlements_view(&self) -> Vec<ExpirySettlement> {
        let mut rows: Vec<ExpirySettlement> = self.settlements.values().cloned().collect();
        rows.sort_by_key(|record| record.contract);
        rows
    }

    pub fn settlement_record(
        &self,
        contract: ContractId,
        user: UserId,
    ) -> Option<OptionSettlement> {
        self.settlement_records.get(&(contract, user)).copied()
    }

    pub fn settlements_for_user(&self, user: UserId) -> Vec<OptionSettlement> {
        let Some(contracts) = self.settlements_by_user.get(&user) else {
            return Vec::new();
        };
        contracts
            .iter()
            .filter_map(|contract| self.settlement_records.get(&(*contract, user)).copied())
            .collect()
    }

    pub fn position(&self, user: UserId, contract: ContractId) -> Option<OptionPosition> {
        self.positions.get(&(user, contract)).copied()
    }

    pub fn position_view(&self, user: UserId, contract: ContractId) -> Option<OptionPositionView> {
        self.position_view_with(user, contract, self.mark_view(contract))
    }

    fn position_view_with(
        &self,
        user: UserId,
        contract: ContractId,
        mark: Option<OptionMark>,
    ) -> Option<OptionPositionView> {
        let position = *self.positions.get(&(user, contract))?;
        if position.state == OptionPositionState::Closed && position.size == Fixed::ZERO {
            return None;
        }
        Some(OptionPositionView {
            position,
            mark,
            contract: self.contracts.get(&contract)?.clone(),
        })
    }

    pub fn positions_view(&self, user: UserId) -> Vec<OptionPositionView> {
        let mut views: Vec<_> = self
            .user_positions
            .range((user, 0)..=(user, ContractId::MAX))
            .filter_map(|(owner, contract)| self.position_view(*owner, *contract))
            .collect();
        views.sort_by_key(|view| view.position.contract);
        views
    }

    /// Global newest-first order page for the read-only status console.
    pub fn orders_page(&self, limit: usize) -> Vec<OrderView> {
        self.orders_recent
            .iter()
            .rev()
            .take(limit.clamp(1, 512))
            .filter_map(|(_, order_id)| self.order_view(*order_id))
            .collect()
    }

    /// All configured contracts, ordered by id.
    pub fn contracts_view(&self) -> Vec<OptionContractSpec> {
        let mut rows: Vec<OptionContractSpec> = self.contracts.values().cloned().collect();
        rows.sort_by_key(|spec| spec.contract_id);
        rows
    }

    /// Collateral rows for the read-only status console.
    pub fn accounts_page(&self, limit: usize) -> Vec<AccountRow> {
        // `accounts` is a BTreeMap, so the page is already key-ordered.
        self.accounts
            .iter()
            .take(limit.clamp(1, 512))
            .map(|(account, buckets)| AccountRow {
                account: *account,
                available: buckets.available,
                held: buckets.held,
            })
            .collect()
    }

    /// Bounded risk sweep page. Closed positions are omitted; the cursor is
    /// `(user, contract)` and callers resume with the last returned pair. The
    /// page carries one contract spec and mark per distinct contract instead
    /// of cloning them into every row.
    pub fn positions_page(
        &self,
        after: Option<(UserId, ContractId)>,
        limit: usize,
    ) -> OptionPositionPage {
        let start = match after {
            Some(after) => std::ops::Bound::Excluded(after),
            None => std::ops::Bound::Unbounded,
        };
        let limit = limit.clamp(1, 512);
        let mut page = OptionPositionPage::default();
        for (user, contract) in self
            .user_positions
            .range((start, std::ops::Bound::Unbounded))
        {
            if page.positions.len() >= limit {
                break;
            }
            self.push_position_page_row(&mut page, *user, *contract);
        }
        page
    }

    /// Bounded risk sweep page for one contract. `start_user` is inclusive;
    /// callers start at `0` and resume at the last user + 1. Closed positions
    /// are omitted like `positions_page`.
    pub fn positions_by_contract(
        &self,
        contract: ContractId,
        start_user: UserId,
        limit: usize,
    ) -> OptionPositionPage {
        let Some(spec) = self.contracts.get(&contract).cloned() else {
            return OptionPositionPage::default();
        };
        let limit = limit.clamp(1, 512);
        let mut positions = Vec::new();
        for (_, user) in self
            .contract_positions
            .range((contract, start_user)..=(contract, UserId::MAX))
        {
            if positions.len() >= limit {
                break;
            }
            let Some(position) = self.positions.get(&(*user, contract)).copied() else {
                continue;
            };
            if position.state == OptionPositionState::Closed && position.size == Fixed::ZERO {
                continue;
            }
            positions.push(position);
        }
        if positions.is_empty() {
            return OptionPositionPage::default();
        }
        OptionPositionPage {
            contracts: BTreeMap::from([(contract, spec)]),
            marks: self
                .mark_view(contract)
                .map(|mark| BTreeMap::from([(contract, mark)]))
                .unwrap_or_default(),
            positions,
        }
    }

    fn push_position_page_row(
        &self,
        page: &mut OptionPositionPage,
        user: UserId,
        contract: ContractId,
    ) {
        let Some(position) = self.positions.get(&(user, contract)).copied() else {
            return;
        };
        if position.state == OptionPositionState::Closed && position.size == Fixed::ZERO {
            return;
        }
        let Some(spec) = self.contracts.get(&contract).cloned() else {
            return;
        };
        if let std::collections::btree_map::Entry::Vacant(entry) = page.contracts.entry(contract) {
            entry.insert(spec);
            if let Some(mark) = self.mark_view(contract) {
                page.marks.insert(contract, mark);
            }
        }
        page.positions.push(position);
    }

    pub fn liquidation(&self, decision_id: DecisionId) -> Option<OptionLiquidation> {
        self.liquidation_decisions.get(&decision_id).cloned()
    }

    pub fn liquidations_for_user(&self, user: UserId, limit: usize) -> Vec<OptionLiquidation> {
        let Some(ids) = self.liquidation_by_user.get(&user) else {
            return Vec::new();
        };
        ids.iter()
            .rev()
            .take(limit.clamp(1, 512))
            .filter_map(|(_, decision_id)| self.liquidation_decisions.get(decision_id).cloned())
            .collect()
    }

    /// Open-interest/risk views for every configured contract. One pass over
    /// positions, used by the public OI projection and operator reads.
    pub fn contract_risks(&self) -> Vec<OptionRiskView> {
        self.contracts
            .iter()
            .map(|(contract, spec)| {
                let (open_interest, positions) = self
                    .contract_open
                    .get(contract)
                    .copied()
                    .unwrap_or((Fixed::ZERO, 0));
                OptionRiskView {
                    contract: *contract,
                    mark: self.mark_view(*contract),
                    insurance: self.insurance.get(&spec.insurance_pool).copied(),
                    open_interest,
                    positions,
                    risk_epoch: self
                        .risk_checkpoints
                        .get(&spec.underlying_id)
                        .map_or(0, |checkpoint| checkpoint.epoch),
                    seq: self.seq,
                }
            })
            .collect()
    }

    pub fn contract_risk(&self, contract: ContractId) -> Option<OptionRiskView> {
        let spec = self.contracts.get(&contract)?;
        let mark = self.mark_view(contract);
        let insurance = self.insurance.get(&spec.insurance_pool).copied();
        let (open_interest, positions) = self
            .contract_open
            .get(&contract)
            .copied()
            .unwrap_or((Fixed::ZERO, 0));
        Some(OptionRiskView {
            contract,
            mark,
            insurance,
            open_interest,
            positions,
            risk_epoch: self
                .risk_checkpoints
                .get(&spec.underlying_id)
                .map_or(0, |checkpoint| checkpoint.epoch),
            seq: self.seq,
        })
    }

    pub fn account_risk(&self, user: UserId, contract: ContractId) -> Option<OptionAccountRisk> {
        let spec = self.contracts.get(&contract)?;
        let policy = self.risk_policies.get(&spec.underlying_id);
        let checkpoint = self.risk_checkpoints.get(&spec.underlying_id);
        let (initial, maintenance, margin, short_pnl) =
            self.account_risk_requirements(user, spec, policy, checkpoint);
        let cash = self.available(user, spec.settlement_asset);
        let equity = cash + margin + short_pnl;
        let free_margin = equity - initial;
        let health = if maintenance > Fixed::ZERO {
            equity / maintenance
        } else {
            Fixed::from_units(1_000)
        };
        let close_only = policy.is_some_and(|policy| {
            health <= policy.close_only_health || self.risk_is_stale(spec, self.seq)
        });
        Some(OptionAccountRisk {
            user,
            underlying_id: spec.underlying_id,
            cash,
            margin_equity: equity,
            initial_margin: initial,
            maintenance_margin: maintenance,
            free_margin,
            health,
            close_only,
            liquidation_health: policy.map_or(Fixed::ZERO, |policy| policy.liquidation_health),
            risk_ts_ms: checkpoint.map_or(0, |checkpoint| checkpoint.ts_ms),
            risk_max_age_ms: policy.map_or(0, |policy| policy.max_risk_age_ms),
            risk_epoch: checkpoint.map_or(0, |checkpoint| checkpoint.epoch),
            seq: self.seq,
        })
    }

    /// Current stress-based IM/MM for one user's short positions in `spec`.
    /// Positions opened before a checkpoint change are re-marked from the
    /// latest replicated stress values; a missing mark falls back to the
    /// snapshot taken at fill so the ledger still reports a stable health.
    fn account_risk_requirements(
        &self,
        user: UserId,
        spec: &OptionContractSpec,
        policy: Option<&OptionRiskPolicy>,
        checkpoint: Option<&OptionRiskCheckpoint>,
    ) -> (Fixed, Fixed, Fixed, Fixed) {
        let mut initial = Fixed::ZERO;
        let mut maintenance = Fixed::ZERO;
        let mut margin = Fixed::ZERO;
        let mut short_pnl = Fixed::ZERO;
        let Some(position) = self.positions.get(&(user, spec.contract_id)) else {
            return (initial, maintenance, margin, short_pnl);
        };
        if !position.is_open() || !position.is_short() {
            return (initial, maintenance, margin, short_pnl);
        }
        let mut im = position.im_per_contract;
        let mut mm = position.mm_per_contract;
        if let (Some(policy), Some(checkpoint)) = (policy, checkpoint)
            && let Some(mark) = checkpoint.mark(spec.contract_id)
        {
            let cap = policy
                .leverage_cap(position.margin_mode)
                .min(spec.max_leverage)
                .max(1);
            let leverage = position.requested_leverage.clamp(1, cap);
            (im, mm, _) = stress_margin_terms(policy, spec, checkpoint, mark, i128::from(leverage));
        }
        initial += im * position.abs_size();
        maintenance += mm * position.abs_size();
        margin += position.margin;
        if let Some(checkpoint) = checkpoint
            && let Some(mark) = checkpoint.mark(spec.contract_id)
        {
            // Shorts gain when the mark falls. Long option value is not
            // counted as collateral in V1.
            short_pnl +=
                (position.entry_price - mark.mark) * spec.contract_multiplier * position.abs_size();
        }
        (initial, maintenance, margin, short_pnl)
    }

    pub fn order_view(&self, order_id: OrderId) -> Option<OrderView> {
        let order = *self.orders.get(&order_id)?;
        Some(OrderView {
            submit: self
                .outbox
                .get(&(order_id, OutboxKind::Submit))
                .map_or(OutboxState::Done, |record| record.state),
            cancel: self
                .outbox
                .get(&(order_id, OutboxKind::Cancel))
                .map(|record| record.state),
            amend: self
                .outbox
                .get(&(order_id, OutboxKind::Amend))
                .map(|record| record.state),
            order,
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
            .map_or(OutboxState::Done, |record| record.state);
        let cancel = self
            .outbox
            .get(&(wait.order_id, OutboxKind::Cancel))
            .map(|record| record.state);
        let amend = self
            .outbox
            .get(&(wait.order_id, OutboxKind::Amend))
            .map(|record| record.state);
        let settled = match wait.kind {
            OutboxKind::Submit => order.engine_sequence.is_some() || order.state.is_terminal(),
            OutboxKind::Cancel => order.state.is_terminal() || cancel == Some(OutboxState::Dead),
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
        let order_id = self.sequence_orders.get(&(target, sequence))?;
        self.order_view(*order_id)
    }

    pub fn order_views(&self, order_ids: &[OrderId]) -> Vec<Option<OrderView>> {
        order_ids
            .iter()
            .map(|order_id| self.order_view(*order_id))
            .collect()
    }

    pub fn orders_by_contract(
        &self,
        contract: ContractId,
        open_only: bool,
        limit: usize,
    ) -> Vec<OrderView> {
        let ids = if open_only {
            self.contract_open_orders.get(&contract)
        } else {
            self.contract_orders.get(&contract)
        };
        let Some(ids) = ids else {
            return Vec::new();
        };
        ids.iter()
            .take(limit.clamp(1, 512))
            .filter_map(|(_, order_id)| self.order_view(*order_id))
            .collect()
    }

    pub fn order_by_client_key(&self, user: UserId, client_key: ClientKey) -> Option<OrderView> {
        let order_id = self.client_keys.get(&(user, client_key))?;
        self.order_view(*order_id)
    }

    /// Newest-first bounded order history for one user. `open_only` keeps
    /// non-terminal orders, which backs the BFF `openOrders` read; without it
    /// the same index serves bounded history.
    pub fn orders_for_user(&self, user: UserId, open_only: bool, limit: usize) -> Vec<OrderView> {
        let ids = if open_only {
            self.user_open_orders.get(&user)
        } else {
            self.user_orders.get(&user)
        };
        let Some(ids) = ids else {
            return Vec::new();
        };
        ids.iter()
            .rev()
            .take(limit.clamp(1, 512))
            .filter_map(|(_, order_id)| self.order_view(*order_id))
            .collect()
    }

    /// Newest-first cursor page over one user's orders. `before_seq` is the
    /// exclusive `created_seq` upper bound; pass `u64::MAX` for the first page
    /// and the last row's `created_seq` for the next. Used by scoped mass
    /// cancel so >128 open orders are processed without a truncated window.
    /// Newest-first scoped order page: optional contract set and side filter,
    /// exclusive `created_seq` cursor. Shared by the native and eapi order
    /// queries so multi-contract targets never leak or truncate silently.
    pub fn orders_for_user_filtered(
        &self,
        user: UserId,
        open_only: bool,
        contracts: Option<&BTreeSet<ContractId>>,
        side: Option<OrderSide>,
        before_seq: u64,
        limit: usize,
    ) -> Vec<OrderView> {
        let ids = if open_only {
            self.user_open_orders.get(&user)
        } else {
            self.user_orders.get(&user)
        };
        let Some(ids) = ids else {
            return Vec::new();
        };
        ids.iter()
            .rev()
            .filter(|(created_seq, _)| *created_seq < before_seq)
            .filter_map(|(_, order_id)| self.order_view(*order_id))
            .filter(|view| {
                contracts.is_none_or(|set| set.contains(&view.order.contract))
                    && side.is_none_or(|wanted| view.order.side == wanted)
            })
            .take(limit.clamp(1, 512))
            .collect()
    }

    /// Underlying-wide account, positions and aggregate risk across every
    /// contract of `underlying` on this ledger (#63d).
    pub fn underlying_account_view(
        &self,
        user: UserId,
        underlying: UnderlyingId,
    ) -> Option<crate::types::OptionUnderlyingAccountView> {
        let spec = self
            .contracts
            .values()
            .find(|spec| spec.underlying_id == underlying)?;
        let asset = spec.settlement_asset;
        let positions: Vec<OptionPositionView> = self
            .positions_view(user)
            .into_iter()
            .filter(|view| {
                self.contracts
                    .get(&view.position.contract)
                    .is_some_and(|spec| spec.underlying_id == underlying)
            })
            .collect();
        let policy = self.risk_policies.get(&underlying);
        let checkpoint = self.risk_checkpoints.get(&underlying);
        let mut initial = Fixed::ZERO;
        let mut maintenance = Fixed::ZERO;
        let mut margin = Fixed::ZERO;
        let mut short_pnl = Fixed::ZERO;
        for contract_spec in self
            .contracts
            .values()
            .filter(|spec| spec.underlying_id == underlying)
        {
            let (i, m, position_margin, pnl) =
                self.account_risk_requirements(user, contract_spec, policy, checkpoint);
            initial += i;
            maintenance += m;
            margin += position_margin;
            short_pnl += pnl;
        }
        let cash = self.available(user, asset);
        let equity = cash + margin + short_pnl;
        let free_margin = equity - initial;
        let health = if maintenance > Fixed::ZERO {
            equity / maintenance
        } else {
            Fixed::from_units(1_000)
        };
        let close_only = policy.is_some_and(|policy| {
            health <= policy.close_only_health || !self.risk_checkpoints.contains_key(&underlying)
        });
        let margin = OptionAccountRisk {
            user,
            underlying_id: underlying,
            cash,
            margin_equity: equity,
            initial_margin: initial,
            maintenance_margin: maintenance,
            free_margin,
            health,
            close_only,
            liquidation_health: policy.map_or(Fixed::ZERO, |policy| policy.liquidation_health),
            risk_ts_ms: checkpoint.map_or(0, |checkpoint| checkpoint.ts_ms),
            risk_max_age_ms: policy.map_or(0, |policy| policy.max_risk_age_ms),
            risk_epoch: checkpoint.map_or(0, |checkpoint| checkpoint.epoch),
            seq: self.seq,
        };
        Some(crate::types::OptionUnderlyingAccountView {
            user,
            underlying_id: underlying,
            asset,
            account: self.account_view(user, asset),
            positions,
            margin: Some(margin),
            seq: self.seq,
        })
    }

    pub fn orders_for_user_before(
        &self,
        user: UserId,
        open_only: bool,
        before_seq: u64,
        limit: usize,
    ) -> Vec<OrderView> {
        let ids = if open_only {
            self.user_open_orders.get(&user)
        } else {
            self.user_orders.get(&user)
        };
        let Some(ids) = ids else {
            return Vec::new();
        };
        ids.iter()
            .rev()
            .filter(|(created_seq, _)| *created_seq < before_seq)
            .take(limit.clamp(1, 512))
            .filter_map(|(_, order_id)| self.order_view(*order_id))
            .collect()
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

    pub fn target_status(&self, target: TargetId) -> Option<TargetStatus> {
        self.target_status.get(&target).cloned()
    }

    pub fn target_closed(&self, target: TargetId) -> bool {
        self.target_status
            .get(&target)
            .is_some_and(|status| status.close_only)
    }

    pub fn bridge_transfer(&self, transfer_id: TransferId) -> Option<BridgeTransfer> {
        self.bridge_transfers.get(&transfer_id).cloned()
    }

    pub fn pending_bridge_transfers(&self, limit: usize) -> Vec<BridgeTransfer> {
        self.bridge_pending
            .iter()
            .take(limit)
            .filter_map(|(_, id)| self.bridge_transfers.get(id).cloned())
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
            .filter(|transfer| state.is_none_or(|wanted| transfer.state == wanted))
            .cloned()
            .collect();
        transfers.sort_by_key(|transfer| (transfer.created_ms, transfer.transfer_id));
        transfers.truncate(limit);
        transfers
    }

    pub fn bridge_transfers_for_user(&self, user: UserId, limit: usize) -> Vec<BridgeTransfer> {
        let Some(ids) = self.bridge_by_user.get(&user) else {
            return Vec::new();
        };
        ids.iter()
            .rev()
            .take(limit)
            .filter_map(|(_, id)| self.bridge_transfers.get(id).cloned())
            .collect()
    }

    pub fn bridge_stats(&self) -> BridgeStats {
        BridgeStats {
            pending: self.bridge_pending.len() as u64,
            complete: self.bridge_complete_count,
            failed: self.bridge_failed_count,
            backed: self.bridge_backing.values().all(|backing| backing.backed),
        }
    }

    /// Total user collateral the bridge must keep backed by the spot escrow.
    pub fn bridge_liability(&self, asset: AssetId) -> Fixed {
        self.asset_liability
            .get(&asset)
            .copied()
            .unwrap_or(Fixed::ZERO)
    }

    pub fn bridge_backing(&self, asset: AssetId) -> Option<BridgeBacking> {
        self.bridge_backing.get(&asset).cloned()
    }

    /// Missing backing data is treated as healthy so a pure option-ledger
    /// test or a not-yet-reconciled unit can trade; an explicit under-backed
    /// observation blocks new risk.
    pub fn bridge_backed(&self, asset: AssetId) -> bool {
        self.bridge_backing
            .get(&asset)
            .is_none_or(|backing| backing.backed)
    }

    pub fn user_state_view(
        &self,
        user: UserId,
        asset: AssetId,
        contract: ContractId,
        transfer_limit: usize,
    ) -> UserStateView {
        let settlement_asset = self
            .contracts
            .get(&contract)
            .map_or(asset, |spec| spec.settlement_asset);
        let account = self.account_view(user, settlement_asset);
        let positions = self.positions_view(user);
        let transfers = self
            .bridge_transfers_for_user(user, transfer_limit.max(1))
            .iter()
            .map(BridgeTransferView::from)
            .collect();
        let mark = self.mark_view(contract);
        let risk = self.contract_risk(contract);
        let margin = self.account_risk(user, contract);
        let settlement = self.settlement_record(contract, user);
        UserStateView {
            user,
            asset: settlement_asset,
            contract,
            account,
            positions,
            transfers,
            mark,
            risk,
            margin,
            settlement,
            seq: self.seq,
        }
    }

    /// One coherent per-user read across every contract. Used by the private
    /// BFF stream for its connect snapshot and coalesced account updates.
    pub fn user_overview(
        &self,
        user: UserId,
        asset: AssetId,
        order_limit: usize,
        transfer_limit: usize,
    ) -> UserOverviewView {
        let settlement_asset = if asset != 0 {
            asset
        } else {
            self.user_positions
                .range((user, 0)..=(user, ContractId::MAX))
                .next()
                .and_then(|(_, contract)| self.contracts.get(contract))
                .map_or_else(
                    || {
                        self.contracts
                            .values()
                            .next()
                            .map_or(0, |spec| spec.settlement_asset)
                    },
                    |spec| spec.settlement_asset,
                )
        };
        let risk = self
            .user_positions
            .range((user, 0)..=(user, ContractId::MAX))
            .next()
            .and_then(|(_, contract)| self.account_risk(user, *contract));
        UserOverviewView {
            user,
            asset: settlement_asset,
            account: self.account_view(user, settlement_asset),
            positions: self.positions_view(user),
            orders: self.orders_for_user(user, false, order_limit.max(1)),
            transfers: self
                .bridge_transfers_for_user(user, transfer_limit.max(1))
                .iter()
                .map(BridgeTransferView::from)
                .collect(),
            settlements: self.settlements_for_user(user),
            risk,
            seq: self.seq,
        }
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

    /// True when a pending outbox record belongs to a contract that no longer
    /// accepts live trading: it is halted/settling/settled/delisted or past its
    /// last-trade timestamp. A dispatcher may claim these records even when the
    /// contract's target is absent from its live target set so it can terminalize
    /// the order (and release its hold) without an engine write.
    fn outbox_cleanup_eligible(&self, order_id: OrderId, now_ms: u64) -> bool {
        let Some(order) = self.orders.get(&order_id) else {
            return false;
        };
        let Some(spec) = self.contracts.get(&order.contract) else {
            return false;
        };
        matches!(
            spec.status,
            ContractStatus::ExpiryHalt
                | ContractStatus::Settling
                | ContractStatus::Settled
                | ContractStatus::Delisted
        ) || now_ms >= spec.last_trade_ts
    }

    fn pending_outbox_page(
        &self,
        claim: Option<(u64, u64)>,
        exclusive_leases: bool,
        limit: usize,
        targets: &[TargetId],
    ) -> Vec<OutboxRecord> {
        let mut records = Vec::new();
        if targets.is_empty() {
            for (_, order_id, kind) in &self.outbox_pending {
                if records.len() >= limit {
                    break;
                }
                let Some(record) = self.outbox.get(&(*order_id, *kind)) else {
                    continue;
                };
                if self.outbox_claimable(record, claim, exclusive_leases) {
                    records.push(*record);
                }
            }
        } else {
            // Merge the already ordered per-target indexes lazily so a page of
            // `limit` records does not materialize and sort every match. Also
            // include targets that are absent from the live dispatcher target
            // set when they only carry cleanup-eligible (expired/retired)
            // records, so a removed chain's pending cancels still drain.
            let requested: FxHashSet<TargetId> = targets.iter().copied().collect();
            let now_ms = claim.map_or(0, |(_, now_ms)| now_ms);
            let mut selected: BTreeSet<TargetId> = requested.iter().copied().collect();
            for (target, index) in &self.outbox_index {
                if selected.contains(target) {
                    continue;
                }
                if index
                    .iter()
                    .any(|(_, order_id, _)| self.outbox_cleanup_eligible(*order_id, now_ms))
                {
                    selected.insert(*target);
                }
            }
            let selected: Vec<TargetId> = selected.into_iter().collect();
            let mut cursors: Vec<_> = selected
                .iter()
                .map(|target| self.outbox_index.get(target).map(|index| index.iter()))
                .collect();
            let mut heap = BinaryHeap::new();
            for (cursor, iter) in cursors.iter_mut().enumerate() {
                if let Some((seq, order_id, kind)) = iter.as_mut().and_then(|iter| iter.next()) {
                    heap.push(Reverse((*seq, *order_id, *kind, cursor)));
                }
            }
            while records.len() < limit {
                let Some(Reverse((_, order_id, kind, cursor))) = heap.pop() else {
                    break;
                };
                if let Some(iter) = cursors[cursor].as_mut()
                    && let Some((seq, order_id, kind)) = iter.next()
                {
                    heap.push(Reverse((*seq, *order_id, *kind, cursor)));
                }
                let target = selected[cursor];
                if !requested.contains(&target) && !self.outbox_cleanup_eligible(order_id, now_ms) {
                    continue;
                }
                let Some(record) = self.outbox.get(&(order_id, kind)) else {
                    continue;
                };
                if self.outbox_claimable(record, claim, exclusive_leases) {
                    records.push(*record);
                }
            }
        }
        records
    }

    /// A pending record is claimable when its lease is unowned, owned by this
    /// worker (unless `exclusive_leases` is set by the idle `AwaitPending`
    /// preview), or expired. Heartbeat/status reads pass `None` and see every
    /// pending record.
    fn outbox_claimable(
        &self,
        record: &OutboxRecord,
        claim: Option<(u64, u64)>,
        exclusive_leases: bool,
    ) -> bool {
        if record.state != OutboxState::Pending {
            return false;
        }
        if let Some((worker, now_ms)) = claim
            && let Some(lease) = self.outbox_leases.get(&(record.order_id, record.kind))
            && (exclusive_leases || lease.owner != worker)
            && lease.expires_at_ms > now_ms
        {
            return false;
        }
        true
    }

    pub fn outbox_lease(&self, order_id: OrderId, kind: OutboxKind) -> Option<OutboxLease> {
        self.outbox_leases.get(&(order_id, kind)).copied()
    }

    pub fn claim_outbox(
        &mut self,
        worker: u64,
        now_ms: u64,
        lease_ms: u64,
        limit: u32,
        targets: &[TargetId],
        seq: u64,
    ) -> Vec<OutboxRecord> {
        let worker = worker.max(1);
        let lease_ms = lease_ms.clamp(1_000, 300_000);
        let records = self.claimable_outbox(worker, now_ms, limit as usize, targets);
        for record in &records {
            self.outbox_leases.insert(
                (record.order_id, record.kind),
                OutboxLease {
                    owner: worker,
                    expires_at_ms: now_ms.saturating_add(lease_ms),
                },
            );
            if let Some(stored) = self.outbox.get_mut(&(record.order_id, record.kind)) {
                stored.attempts = stored.attempts.saturating_add(1);
            }
        }
        if !records.is_empty() {
            self.seq = seq;
        }
        records
    }

    fn outbox_target(&self, order_id: OrderId) -> Option<TargetId> {
        let order = self.orders.get(&order_id)?;
        self.contracts.get(&order.contract).map(|spec| spec.target)
    }

    fn push_outbox(&mut self, order_id: OrderId, kind: OutboxKind, state: OutboxState, seq: u64) {
        let record = OutboxRecord {
            order_id,
            kind,
            state,
            attempts: 0,
            seq,
        };
        if let Some(previous) = self.outbox.insert((order_id, kind), record)
            && previous.state == OutboxState::Pending
        {
            self.outbox_pending.remove(&(previous.seq, order_id, kind));
            if let Some(target) = self.outbox_target(order_id)
                && let Some(index) = self.outbox_index.get_mut(&target)
            {
                index.remove(&(previous.seq, order_id, kind));
            }
        }
        if state == OutboxState::Pending {
            self.outbox_pending.insert((seq, order_id, kind));
            if let Some(target) = self.outbox_target(order_id) {
                self.outbox_index
                    .entry(target)
                    .or_default()
                    .insert((seq, order_id, kind));
            }
        }
    }

    fn mark_outbox(&mut self, order_id: OrderId, kind: OutboxKind, state: OutboxState) {
        let Some(record) = self.outbox.get_mut(&(order_id, kind)) else {
            return;
        };
        let seq = record.seq;
        let was_pending = record.state == OutboxState::Pending;
        record.state = state;
        self.outbox_leases.remove(&(order_id, kind));
        if was_pending && state != OutboxState::Pending {
            self.outbox_pending.remove(&(seq, order_id, kind));
            if let Some(target) = self.outbox_target(order_id)
                && let Some(index) = self.outbox_index.get_mut(&target)
            {
                index.remove(&(seq, order_id, kind));
            }
        }
    }

    fn adjust_user_available(&mut self, user: UserId, asset: AssetId, delta: Fixed) {
        if delta == Fixed::ZERO {
            return;
        }
        self.accounts
            .entry(AccountKey::user(user, asset))
            .or_default()
            .available += delta;
        self.adjust_asset_liability(asset, delta);
    }

    fn adjust_user_held(&mut self, user: UserId, asset: AssetId, delta: Fixed) {
        if delta == Fixed::ZERO {
            return;
        }
        self.accounts
            .entry(AccountKey::user(user, asset))
            .or_default()
            .held += delta;
        self.adjust_asset_liability(asset, delta);
    }

    fn adjust_asset_liability(&mut self, asset: AssetId, delta: Fixed) {
        let entry = self.asset_liability.entry(asset).or_insert(Fixed::ZERO);
        *entry += delta;
        if *entry == Fixed::ZERO {
            self.asset_liability.remove(&asset);
        }
    }

    fn index_new_order(&mut self, order: &OrderIntent) {
        let key = (order.created_seq, order.id);
        self.contract_orders
            .entry(order.contract)
            .or_default()
            .insert(key);
        if !order.state.is_terminal() {
            self.contract_open_orders
                .entry(order.contract)
                .or_default()
                .insert(key);
            self.user_open_orders
                .entry(order.user)
                .or_default()
                .insert(key);
        }
    }

    fn remove_order_indexes(&mut self, order: &OrderIntent) {
        let key = (order.created_seq, order.id);
        if let Some(ids) = self.contract_orders.get_mut(&order.contract) {
            ids.remove(&key);
            if ids.is_empty() {
                self.contract_orders.remove(&order.contract);
            }
        }
        if let Some(ids) = self.contract_open_orders.get_mut(&order.contract) {
            ids.remove(&key);
            if ids.is_empty() {
                self.contract_open_orders.remove(&order.contract);
            }
        }
        if let Some(ids) = self.user_open_orders.get_mut(&order.user) {
            ids.remove(&key);
            if ids.is_empty() {
                self.user_open_orders.remove(&order.user);
            }
        }
    }

    fn sync_open_order_index(&mut self, order_id: OrderId) {
        let Some(order) = self.orders.get(&order_id).copied() else {
            return;
        };
        let key = (order.created_seq, order_id);
        if order.state.is_terminal() {
            if let Some(ids) = self.contract_open_orders.get_mut(&order.contract) {
                ids.remove(&key);
                if ids.is_empty() {
                    self.contract_open_orders.remove(&order.contract);
                }
            }
            if let Some(ids) = self.user_open_orders.get_mut(&order.user) {
                ids.remove(&key);
                if ids.is_empty() {
                    self.user_open_orders.remove(&order.user);
                }
            }
        } else {
            self.contract_open_orders
                .entry(order.contract)
                .or_default()
                .insert(key);
            self.user_open_orders
                .entry(order.user)
                .or_default()
                .insert(key);
        }
    }

    fn external(&mut self, asset: AssetId) -> &mut Buckets {
        self.accounts
            .entry(AccountKey::external(asset))
            .or_default()
    }

    fn fee(&mut self, asset: AssetId) -> &mut Buckets {
        self.accounts.entry(AccountKey::fee(asset)).or_default()
    }

    fn clearing(&mut self, asset: AssetId) -> &mut Buckets {
        self.accounts
            .entry(AccountKey::clearing(asset))
            .or_default()
    }

    fn insurance_account(&mut self, pool: u32, asset: AssetId) -> &mut Buckets {
        self.accounts
            .entry(AccountKey::insurance(pool, asset))
            .or_default()
    }
}

/// Row of the canonical, sorted snapshot body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalState {
    pub accounts: Vec<(AccountKey, Buckets)>,
    pub holds: Vec<(HoldId, Hold)>,
    pub contracts: Vec<OptionContractSpec>,
    pub risk_policies: Vec<OptionRiskPolicy>,
    pub risk_checkpoints: Vec<OptionRiskCheckpoint>,
    pub positions: Vec<OptionPosition>,
    pub orders: Vec<OrderIntent>,
    pub outbox: Vec<OutboxRecord>,
    pub outbox_leases: Vec<(OrderId, OutboxKind, OutboxLease)>,
    pub target_status: Vec<TargetStatus>,
    pub engine_cursors: Vec<(TargetId, u64, EventId)>,
    pub seen_fills: Vec<FillKey>,
    pub insurance: Vec<InsuranceFund>,
    pub settlements: Vec<ExpirySettlement>,
    pub settlement_records: Vec<OptionSettlement>,
    pub margin_decisions: Vec<MarginAdjustment>,
    pub liquidation_decisions: Vec<OptionLiquidation>,
    pub bridge_transfers: Vec<BridgeTransfer>,
    pub bridge_backing: Vec<BridgeBacking>,
    pub transfers: Vec<(TransferId, TransferRecord)>,
    pub terminal_orders: Vec<OrderId>,
    pub bridge_terminal: Vec<TransferId>,
    pub seq: u64,
    /// Durable `order_id -> clientOrderId` mapping (snapshot v4). A v3
    /// snapshot loads with an empty mapping.
    pub client_order_ids: Vec<(OrderId, String)>,
    /// Replicated fill history (snapshot v5). A v4 snapshot loads with no
    /// fill rows.
    pub fill_records: Vec<OptionFillRecord>,
}

/// Canonical state before the v5 replicated fill history. Only the snapshot
/// decoder uses it: a v4 body has no `fill_records` trailing vector.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct CanonicalStateV4 {
    pub accounts: Vec<(AccountKey, Buckets)>,
    pub holds: Vec<(HoldId, Hold)>,
    pub contracts: Vec<OptionContractSpec>,
    pub risk_policies: Vec<OptionRiskPolicy>,
    pub risk_checkpoints: Vec<OptionRiskCheckpoint>,
    pub positions: Vec<OptionPosition>,
    pub orders: Vec<OrderIntent>,
    pub outbox: Vec<OutboxRecord>,
    pub outbox_leases: Vec<(OrderId, OutboxKind, OutboxLease)>,
    pub target_status: Vec<TargetStatus>,
    pub engine_cursors: Vec<(TargetId, u64, EventId)>,
    pub seen_fills: Vec<FillKey>,
    pub insurance: Vec<InsuranceFund>,
    pub settlements: Vec<ExpirySettlement>,
    pub settlement_records: Vec<OptionSettlement>,
    pub margin_decisions: Vec<MarginAdjustment>,
    pub liquidation_decisions: Vec<OptionLiquidation>,
    pub bridge_transfers: Vec<BridgeTransfer>,
    pub bridge_backing: Vec<BridgeBacking>,
    pub transfers: Vec<(TransferId, TransferRecord)>,
    pub terminal_orders: Vec<OrderId>,
    pub bridge_terminal: Vec<TransferId>,
    pub seq: u64,
    pub client_order_ids: Vec<(OrderId, String)>,
}

impl From<CanonicalStateV4> for CanonicalState {
    fn from(state: CanonicalStateV4) -> Self {
        Self {
            accounts: state.accounts,
            holds: state.holds,
            contracts: state.contracts,
            risk_policies: state.risk_policies,
            risk_checkpoints: state.risk_checkpoints,
            positions: state.positions,
            orders: state.orders,
            outbox: state.outbox,
            outbox_leases: state.outbox_leases,
            target_status: state.target_status,
            engine_cursors: state.engine_cursors,
            seen_fills: state.seen_fills,
            insurance: state.insurance,
            settlements: state.settlements,
            settlement_records: state.settlement_records,
            margin_decisions: state.margin_decisions,
            liquidation_decisions: state.liquidation_decisions,
            bridge_transfers: state.bridge_transfers,
            bridge_backing: state.bridge_backing,
            transfers: state.transfers,
            terminal_orders: state.terminal_orders,
            bridge_terminal: state.bridge_terminal,
            seq: state.seq,
            client_order_ids: state.client_order_ids,
            fill_records: Vec::new(),
        }
    }
}

/// Canonical state before the v4 client-order-id mapping. Only the snapshot
/// decoder uses it: postcard is not self-describing, so a v3 body cannot be
/// decoded into the extended `CanonicalState` without this shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CanonicalStateV3 {
    pub accounts: Vec<(AccountKey, Buckets)>,
    pub holds: Vec<(HoldId, Hold)>,
    pub contracts: Vec<OptionContractSpec>,
    pub risk_policies: Vec<OptionRiskPolicy>,
    pub risk_checkpoints: Vec<OptionRiskCheckpoint>,
    pub positions: Vec<OptionPosition>,
    pub orders: Vec<OrderIntent>,
    pub outbox: Vec<OutboxRecord>,
    pub outbox_leases: Vec<(OrderId, OutboxKind, OutboxLease)>,
    pub target_status: Vec<TargetStatus>,
    pub engine_cursors: Vec<(TargetId, u64, EventId)>,
    pub seen_fills: Vec<FillKey>,
    pub insurance: Vec<InsuranceFund>,
    pub settlements: Vec<ExpirySettlement>,
    pub settlement_records: Vec<OptionSettlement>,
    pub margin_decisions: Vec<MarginAdjustment>,
    pub liquidation_decisions: Vec<OptionLiquidation>,
    pub bridge_transfers: Vec<BridgeTransfer>,
    pub bridge_backing: Vec<BridgeBacking>,
    pub transfers: Vec<(TransferId, TransferRecord)>,
    pub terminal_orders: Vec<OrderId>,
    pub bridge_terminal: Vec<TransferId>,
    pub seq: u64,
}

impl From<CanonicalStateV3> for CanonicalState {
    fn from(state: CanonicalStateV3) -> Self {
        Self {
            accounts: state.accounts,
            holds: state.holds,
            contracts: state.contracts,
            risk_policies: state.risk_policies,
            risk_checkpoints: state.risk_checkpoints,
            positions: state.positions,
            orders: state.orders,
            outbox: state.outbox,
            outbox_leases: state.outbox_leases,
            target_status: state.target_status,
            engine_cursors: state.engine_cursors,
            seen_fills: state.seen_fills,
            insurance: state.insurance,
            settlements: state.settlements,
            settlement_records: state.settlement_records,
            margin_decisions: state.margin_decisions,
            liquidation_decisions: state.liquidation_decisions,
            bridge_transfers: state.bridge_transfers,
            bridge_backing: state.bridge_backing,
            transfers: state.transfers,
            terminal_orders: state.terminal_orders,
            bridge_terminal: state.bridge_terminal,
            seq: state.seq,
            client_order_ids: Vec::new(),
            fill_records: Vec::new(),
        }
    }
}

const MAX_REASON_TEXT: usize = 256;

impl OptionState {
    /// Applies one replicated command and returns its per-command sequence.
    /// `Batch` applies each sub-command in order, so every sub-command keeps
    /// its own sequence.
    pub fn apply(&mut self, command: &OptionCommand) -> OptionResponse {
        if let OptionCommand::Batch { commands } = command {
            // Batches nest: the submit writer wraps every queued command in
            // its own `Batch`, so a client `SubmitBatch` arrives as a batch
            // containing one batch. Applying recursively gives the writer one
            // response per entry and the API one response per client command.
            let mut batch = Vec::with_capacity(commands.len());
            for sub in commands {
                batch.push(self.apply(sub));
            }
            return OptionResponse {
                seq: self.seq,
                outcome: OptionOutcome::Batch {
                    applied: batch.len() as u32,
                },
                records: Vec::new(),
                batch,
            };
        }

        self.seq = self.seq.saturating_add(1);
        let seq = self.seq;
        match self.apply_inner(command, seq) {
            Ok(outcome) => {
                self.emit_command_events(command);
                let records = self.response_records(&outcome);
                OptionResponse {
                    seq,
                    outcome,
                    records,
                    batch: Vec::new(),
                }
            }
            Err(code) => OptionResponse {
                seq,
                outcome: OptionOutcome::Rejected { code },
                records: Vec::new(),
                batch: Vec::new(),
            },
        }
    }

    /// Drains the user-scoped changes derived from the commands applied since
    /// the last call. The state machine publishes them after releasing its
    /// lock; they are never serialized.
    pub fn take_user_events(&mut self) -> Vec<OptionUserEvent> {
        std::mem::take(&mut self.user_events)
    }

    fn push_user_event(
        &mut self,
        user: UserId,
        contract: ContractId,
        order_id: Option<OrderId>,
        kind: OptionUserEventKind,
        fill: Option<OptionEvent>,
    ) {
        if user == 0 {
            return;
        }
        self.user_events.push(OptionUserEvent {
            user,
            contract,
            order_id,
            kind,
            fill,
        });
    }

    fn order_user_event(
        &mut self,
        order_id: OrderId,
        kind: OptionUserEventKind,
        fill: Option<OptionEvent>,
    ) {
        let Some(order) = self.orders.get(&order_id).copied() else {
            return;
        };
        self.push_user_event(order.user, order.contract, Some(order.id), kind, fill);
    }

    fn sequence_user_event(&mut self, target: TargetId, sequence: u64, kind: OptionUserEventKind) {
        let Some(order_id) = self.sequence_orders.get(&(target, sequence)).copied() else {
            return;
        };
        self.order_user_event(order_id, kind, None);
    }

    /// Derives the private-stream events for one successfully applied command.
    /// Fills are emitted inside `apply_fill` because only that path knows
    /// which events were actually accepted; this covers the order lifecycle,
    /// collateral, margin, bridge and settlement transitions.
    fn emit_command_events(&mut self, command: &OptionCommand) {
        match command {
            OptionCommand::CreditCollateral { user, .. }
            | OptionCommand::DebitCollateral { user, .. } => {
                self.push_user_event(*user, 0, None, OptionUserEventKind::RiskChanged, None);
            }
            OptionCommand::PlaceOptionIntent { order_id, .. }
            | OptionCommand::PlaceOptionIntentWithClientOrderId { order_id, .. }
            | OptionCommand::CancelOptionIntent { order_id }
            | OptionCommand::AmendOptionIntent { order_id, .. }
            | OptionCommand::BindOptionOrder { order_id, .. }
            | OptionCommand::RejectOptionOrder { order_id }
            | OptionCommand::ConfirmAmend { order_id }
            | OptionCommand::RejectAmend { order_id }
            | OptionCommand::RejectCancelIntent { order_id }
            | OptionCommand::AckAmendDispatchAt { order_id, .. }
            | OptionCommand::CancelOptionOrder { order_id }
            | OptionCommand::ExpireOptionOrder { order_id } => {
                self.order_user_event(*order_id, OptionUserEventKind::OrderChanged, None);
            }
            OptionCommand::AdjustOptionMargin { user, contract, .. }
            | OptionCommand::LiquidateOptionPosition { user, contract, .. } => {
                self.push_user_event(
                    *user,
                    *contract,
                    None,
                    OptionUserEventKind::RiskChanged,
                    None,
                );
            }
            OptionCommand::BeginBridgeTransfer { user, .. } => {
                self.push_user_event(*user, 0, None, OptionUserEventKind::TransferChanged, None);
            }
            OptionCommand::AdvanceBridgeTransfer { transfer_id, .. }
            | OptionCommand::FailBridgeTransfer { transfer_id, .. } => {
                if let Some(user) = self
                    .bridge_transfers
                    .get(transfer_id)
                    .map(|transfer| transfer.user)
                {
                    self.push_user_event(user, 0, None, OptionUserEventKind::TransferChanged, None);
                }
            }
            OptionCommand::SettleExpiryBatch { .. } => {
                // `settle_expiry` emits the per-user risk change as it settles
                // each position, so this branch does not rescan settlement
                // history.
            }
            OptionCommand::ApplyOptionEvents { target, events, .. } => {
                for event in events.iter() {
                    let kind = match event.kind {
                        // Emitted by `apply_fill` with the exact fill payload.
                        // `Rejected` is an engine-request rejection that the
                        // dispatcher settles with its own terminal command, so
                        // the event itself does not change the ledger order.
                        OptionEventKind::Fill
                        | OptionEventKind::Triggered
                        | OptionEventKind::Rejected => continue,
                        OptionEventKind::Rested
                        | OptionEventKind::Cancelled
                        | OptionEventKind::Expired
                        | OptionEventKind::Amended => OptionUserEventKind::OrderChanged,
                    };
                    let sequence = event
                        .previous_sequence
                        .filter(|sequence| self.sequence_orders.contains_key(&(*target, *sequence)))
                        .unwrap_or(event.order_sequence);
                    self.sequence_user_event(*target, sequence, kind);
                }
            }
            _ => {}
        }
    }

    fn response_records(&self, outcome: &OptionOutcome) -> Vec<OutboxRecord> {
        if let OptionOutcome::OutboxClaimed { records } = outcome {
            return records.clone();
        }
        let order_id = match outcome {
            OptionOutcome::Intent { order_id, .. } | OptionOutcome::Bound { order_id, .. } => {
                *order_id
            }
            _ => return Vec::new(),
        };
        let mut records = Vec::with_capacity(3);
        for kind in [OutboxKind::Submit, OutboxKind::Cancel, OutboxKind::Amend] {
            if let Some(record) = self.outbox.get(&(order_id, kind))
                && record.state == OutboxState::Pending
            {
                records.push(*record);
            }
        }
        records.sort_by_key(|record| (record.seq, record.kind));
        records
    }

    fn apply_inner(
        &mut self,
        command: &OptionCommand,
        seq: u64,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        match command {
            OptionCommand::Noop => Ok(OptionOutcome::Empty),
            OptionCommand::Batch { .. } => Err(OptionErrorCode::InvalidBatch),
            OptionCommand::ConfigureContract { spec } => self.configure_contract(spec),
            OptionCommand::SetRiskPolicy { policy } => self.set_risk_policy(policy),
            OptionCommand::SetRiskCheckpoint { checkpoint } => self.set_risk_checkpoint(checkpoint),
            OptionCommand::CreditCollateral {
                transfer_id,
                user,
                asset,
                amount,
            } => self.transfer(*transfer_id, *user, *asset, *amount, true, seq),
            OptionCommand::DebitCollateral {
                transfer_id,
                user,
                asset,
                amount,
            } => self.transfer(*transfer_id, *user, *asset, *amount, false, seq),
            OptionCommand::PlaceOptionIntent {
                order_id,
                client_key,
                user,
                contract,
                side,
                price,
                volume,
                margin_mode,
                requested_leverage,
                expected_risk_epoch,
                max_initial_margin,
                reduce_only,
                hold_id,
                now_ms,
                engine_order,
            } => self.place_intent(
                *order_id,
                *client_key,
                *user,
                *contract,
                *side,
                *price,
                *volume,
                *margin_mode,
                *requested_leverage,
                *expected_risk_epoch,
                *max_initial_margin,
                *reduce_only,
                *hold_id,
                *now_ms,
                engine_order,
                None,
                seq,
            ),
            OptionCommand::PlaceOptionIntentWithClientOrderId {
                order_id,
                client_key,
                user,
                contract,
                side,
                price,
                volume,
                margin_mode,
                requested_leverage,
                expected_risk_epoch,
                max_initial_margin,
                reduce_only,
                hold_id,
                now_ms,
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
                *margin_mode,
                *requested_leverage,
                *expected_risk_epoch,
                *max_initial_margin,
                *reduce_only,
                *hold_id,
                *now_ms,
                engine_order,
                Some(client_order_id.as_str()),
                seq,
            ),
            OptionCommand::CancelOptionIntent { order_id } => self.cancel_intent(*order_id, seq),
            OptionCommand::AmendOptionIntent {
                order_id,
                new_price,
                new_volume,
                now_ms,
            } => self.amend_intent(*order_id, *new_price, *new_volume, *now_ms, seq),
            OptionCommand::SetTargetStatus {
                target,
                close_only,
                reason,
            } => self.set_target_status(*target, *close_only, reason, seq),
            OptionCommand::BindOptionOrder {
                order_id,
                engine_id,
                engine_sequence,
            } => self.bind_order(*order_id, *engine_id, *engine_sequence, seq),
            OptionCommand::RejectOptionOrder { order_id } => {
                self.terminate_by_command(*order_id, OrderState::Rejected, seq)
            }
            OptionCommand::ConfirmAmend { order_id } => self.confirm_amend(*order_id, seq),
            OptionCommand::RejectAmend { order_id } => self.reject_amend(*order_id, seq),
            OptionCommand::AckAmendDispatch { order_id } => self.ack_amend_dispatch(*order_id),
            OptionCommand::AckAmendDispatchAt {
                order_id,
                engine_sequence,
            } => self.ack_amend_dispatch_at(*order_id, *engine_sequence),
            OptionCommand::RejectCancelIntent { order_id } => {
                self.reject_cancel_intent(*order_id, seq)
            }
            OptionCommand::CancelOptionOrder { order_id } => {
                self.terminate_by_command(*order_id, OrderState::Cancelled, seq)
            }
            OptionCommand::ExpireOptionOrder { order_id } => {
                self.terminate_by_command(*order_id, OrderState::Expired, seq)
            }
            OptionCommand::ApplyOptionEvents {
                target,
                engine_id,
                events,
            } => self.apply_events(*target, *engine_id, events, seq),
            OptionCommand::AdjustOptionMargin {
                decision_id,
                user,
                contract,
                position_seq,
                target_initial_margin,
                risk_epoch,
            } => self.adjust_margin(
                *decision_id,
                *user,
                *contract,
                *position_seq,
                *target_initial_margin,
                *risk_epoch,
                seq,
            ),
            OptionCommand::LiquidateOptionPosition {
                decision_id,
                user,
                contract,
                position_seq,
                mark_epoch,
                execution_price,
                reason,
                evidence,
                now_ms,
            } => self.liquidate_position(
                *decision_id,
                *user,
                *contract,
                *position_seq,
                *mark_epoch,
                *execution_price,
                reason,
                evidence,
                *now_ms,
                seq,
            ),
            OptionCommand::SettleExpiryBatch {
                contract,
                epoch,
                settlement_price,
                settlement_ts,
                evidence,
                max_positions,
            } => self.settle_expiry(
                *contract,
                *epoch,
                *settlement_price,
                *settlement_ts,
                evidence,
                *max_positions,
                seq,
            ),
            OptionCommand::SetContractStatus { contract, status } => {
                self.set_contract_status(*contract, *status)
            }
            OptionCommand::AdminCloseContract {
                contract,
                settlement_price,
                now_ms,
                reason,
            } => self.admin_close_contract(*contract, *settlement_price, *now_ms, reason, seq),
            OptionCommand::FundInsurance {
                transfer_id,
                pool,
                asset,
                amount,
            } => self.fund_insurance(*transfer_id, *pool, *asset, *amount, seq),
            OptionCommand::ClaimOutbox {
                worker,
                now_ms,
                lease_ms,
                limit,
                targets,
            } => {
                let records = self.claim_outbox(*worker, *now_ms, *lease_ms, *limit, targets, seq);
                Ok(OptionOutcome::OutboxClaimed { records })
            }
            OptionCommand::BeginBridgeTransfer {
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
            OptionCommand::AdvanceBridgeTransfer {
                transfer_id,
                to,
                now_ms,
            } => self.advance_bridge_transfer(*transfer_id, *to, *now_ms, seq),
            OptionCommand::FailBridgeTransfer {
                transfer_id,
                reason,
                now_ms,
            } => self.fail_bridge_transfer(*transfer_id, reason, *now_ms, seq),
            OptionCommand::SetBridgeBacking {
                asset,
                spot_escrow,
                liability,
                reason,
                now_ms,
            } => self.set_bridge_backing(*asset, *spot_escrow, *liability, reason, *now_ms, seq),
            OptionCommand::RescheduleContract {
                contract,
                expiry_ts,
                last_trade_ts,
                settlement_ts,
            } => self.reschedule_contract(*contract, *expiry_ts, *last_trade_ts, *settlement_ts),
        }
    }

    fn reschedule_contract(
        &mut self,
        contract: ContractId,
        expiry_ts: u64,
        last_trade_ts: u64,
        settlement_ts: u64,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        let current = self
            .contracts
            .get(&contract)
            .cloned()
            .ok_or(OptionErrorCode::UnknownContract)?;
        if self.settlements.contains_key(&contract)
            || matches!(
                current.status,
                ContractStatus::Settling | ContractStatus::Settled | ContractStatus::Delisted
            )
        {
            return Err(OptionErrorCode::ContractClosed);
        }
        let mut updated = current;
        updated.expiry_ts = expiry_ts;
        updated.last_trade_ts = last_trade_ts;
        updated.settlement_ts = settlement_ts;
        updated.validate()?;
        self.contracts.insert(contract, updated);
        Ok(OptionOutcome::ContractRescheduled {
            contract,
            expiry_ts,
            last_trade_ts,
            settlement_ts,
        })
    }

    fn configure_contract(
        &mut self,
        spec: &OptionContractSpec,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        spec.validate()?;
        if let Some(existing) = self.contracts.get(&spec.contract_id) {
            if existing == spec {
                return Ok(OptionOutcome::Configured {
                    contract: spec.contract_id,
                });
            }
            return Err(OptionErrorCode::ContractExists);
        }
        if self
            .contracts
            .values()
            .any(|existing| existing.target == spec.target)
        {
            // One contract per engine target in V1.
            return Err(OptionErrorCode::InvalidContract);
        }
        if !self.insurance.contains_key(&spec.insurance_pool) {
            self.trim_insurance();
            if self.insurance.len() >= INSURANCE_POOL_LIMIT {
                return Err(OptionErrorCode::InvalidContract);
            }
        }
        self.contracts.insert(spec.contract_id, spec.clone());
        self.insurance
            .entry(spec.insurance_pool)
            .or_insert(InsuranceFund {
                pool: spec.insurance_pool,
                balance: Fixed::ZERO,
            });
        self.trim_contracts();
        Ok(OptionOutcome::Configured {
            contract: spec.contract_id,
        })
    }

    fn set_risk_policy(
        &mut self,
        policy: &OptionRiskPolicy,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        policy.validate()?;
        self.risk_policies
            .insert(policy.underlying_id, policy.clone());
        Ok(OptionOutcome::RiskPolicy {
            underlying: policy.underlying_id,
            epoch: self
                .risk_checkpoints
                .get(&policy.underlying_id)
                .map_or(0, |checkpoint| checkpoint.epoch),
        })
    }

    fn set_risk_checkpoint(
        &mut self,
        checkpoint: &OptionRiskCheckpoint,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        if checkpoint.underlying_id == 0
            || checkpoint.underlying_price <= Fixed::ZERO
            || checkpoint.ts_ms == 0
            || checkpoint.marks.is_empty()
        {
            return Err(OptionErrorCode::InvalidRiskCheckpoint);
        }
        if let Some(previous) = self.risk_checkpoints.get(&checkpoint.underlying_id)
            && checkpoint.epoch <= previous.epoch
        {
            return Err(OptionErrorCode::StaleRisk);
        }
        let mut seen = BTreeSet::new();
        let mut marks = Vec::with_capacity(checkpoint.marks.len());
        for mark in &checkpoint.marks {
            if !seen.insert(mark.contract)
                || mark.mark < Fixed::ZERO
                || mark.iv < Fixed::ZERO
                || mark.stress_im_per_contract < mark.stress_mm_per_contract
                || mark.stress_mm_per_contract < Fixed::ZERO
            {
                return Err(OptionErrorCode::InvalidRiskCheckpoint);
            }
            let Some(spec) = self.contracts.get(&mark.contract) else {
                // A lagging pricer projection can carry a contract that the
                // ledger already pruned. Ignore the stale mark (counted) so it
                // cannot block every new short in the underlying (#56/R2).
                self.ignored_marks = self.ignored_marks.saturating_add(1);
                continue;
            };
            if spec.underlying_id != checkpoint.underlying_id {
                return Err(OptionErrorCode::InvalidRiskCheckpoint);
            }
            if matches!(
                spec.status,
                ContractStatus::Settled | ContractStatus::Delisted
            ) {
                // Terminal contracts are no longer risk inputs.
                self.ignored_marks = self.ignored_marks.saturating_add(1);
                continue;
            }
            marks.push(*mark);
        }
        let filtered = OptionRiskCheckpoint {
            marks,
            ..checkpoint.clone()
        };
        let contracts = filtered.marks.len() as u32;
        self.risk_checkpoints
            .insert(checkpoint.underlying_id, filtered);
        Ok(OptionOutcome::RiskCheckpoint {
            underlying: checkpoint.underlying_id,
            epoch: checkpoint.epoch,
            contracts,
        })
    }

    fn transfer(
        &mut self,
        transfer_id: TransferId,
        user: UserId,
        asset: AssetId,
        amount: Fixed,
        credit: bool,
        _seq: u64,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        if amount <= Fixed::ZERO || user == 0 || asset == 0 {
            return Err(OptionErrorCode::InvalidOrder);
        }
        if let Some(existing) = self.transfers.get(&transfer_id) {
            if existing.user != user
                || existing.asset != asset
                || existing.amount != amount
                || existing.credit != credit
            {
                return Err(OptionErrorCode::TransferConflict);
            }
            let view = self.account_view(user, asset);
            return Ok(OptionOutcome::Applied {
                available: view.available,
                held: view.held,
            });
        }
        if credit {
            self.accounts
                .entry(AccountKey::external(asset))
                .or_default()
                .available -= amount;
            self.adjust_user_available(user, asset, amount);
        } else {
            if self.available(user, asset) < amount {
                return Err(OptionErrorCode::InsufficientCollateral);
            }
            self.adjust_user_available(user, asset, -amount);
            self.external(asset).available += amount;
        }
        self.transfers.insert(
            transfer_id,
            TransferRecord {
                user,
                asset,
                amount,
                credit,
            },
        );
        self.trim_transfers();
        let view = self.account_view(user, asset);
        Ok(OptionOutcome::Applied {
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
    ) -> Result<OptionOutcome, OptionErrorCode> {
        if amount <= Fixed::ZERO || user == 0 || transfer_id & BRIDGE_REF_NAMESPACE != 0 {
            return Err(OptionErrorCode::InvalidBridgeTransfer);
        }
        if let Some(existing) = self.bridge_transfers.get(&transfer_id) {
            if existing.user != user
                || existing.asset != asset
                || existing.amount != amount
                || existing.direction != direction
            {
                return Err(OptionErrorCode::TransferConflict);
            }
            return Ok(OptionOutcome::BridgeTransfer {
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
        self.bridge_by_user
            .entry(user)
            .or_default()
            .insert((now_ms, transfer_id));
        self.bridge_transfers.insert(transfer_id, transfer);
        Ok(OptionOutcome::BridgeTransfer {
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
    ) -> Result<OptionOutcome, OptionErrorCode> {
        let transfer = self
            .bridge_transfers
            .get(&transfer_id)
            .ok_or(OptionErrorCode::UnknownBridgeTransfer)?;
        if transfer.state == to {
            return Ok(OptionOutcome::BridgeTransfer {
                transfer_id,
                direction: transfer.direction,
                state: transfer.state,
            });
        }
        if bridge_next(transfer.direction, transfer.state) != Some(to) {
            return Err(OptionErrorCode::InvalidBridgeTransition);
        }
        let (created_ms, direction, terminal) = {
            let transfer = self
                .bridge_transfers
                .get_mut(&transfer_id)
                .ok_or(OptionErrorCode::UnknownBridgeTransfer)?;
            transfer.state = to;
            transfer.updated_ms = now_ms;
            transfer.updated_seq = seq;
            (transfer.created_ms, transfer.direction, to.is_terminal())
        };
        if terminal {
            self.bridge_pending.remove(&(created_ms, transfer_id));
            match to {
                BridgeState::Complete => self.bridge_complete_count += 1,
                BridgeState::Failed => self.bridge_failed_count += 1,
                _ => {}
            }
            self.record_terminal_bridge_transfer(transfer_id);
        }
        Ok(OptionOutcome::BridgeTransfer {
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
    ) -> Result<OptionOutcome, OptionErrorCode> {
        if reason.len() > MAX_REASON_TEXT {
            return Err(OptionErrorCode::InvalidBridgeTransfer);
        }
        let transfer = self
            .bridge_transfers
            .get(&transfer_id)
            .ok_or(OptionErrorCode::UnknownBridgeTransfer)?;
        if transfer.state == BridgeState::Complete {
            return Err(OptionErrorCode::InvalidBridgeTransition);
        }
        if transfer.state == BridgeState::Failed {
            return Ok(OptionOutcome::BridgeTransfer {
                transfer_id,
                direction: transfer.direction,
                state: transfer.state,
            });
        }
        let (created_ms, direction) = {
            let transfer = self
                .bridge_transfers
                .get_mut(&transfer_id)
                .ok_or(OptionErrorCode::UnknownBridgeTransfer)?;
            transfer.reason = reason.to_string();
            transfer.updated_ms = now_ms;
            transfer.updated_seq = seq;
            transfer.state = BridgeState::Failed;
            (transfer.created_ms, transfer.direction)
        };
        self.bridge_pending.remove(&(created_ms, transfer_id));
        self.bridge_failed_count += 1;
        self.record_terminal_bridge_transfer(transfer_id);
        Ok(OptionOutcome::BridgeTransfer {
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
    ) -> Result<OptionOutcome, OptionErrorCode> {
        if asset == 0
            || spot_escrow < Fixed::ZERO
            || liability < Fixed::ZERO
            || reason.len() > MAX_REASON_TEXT
        {
            return Err(OptionErrorCode::InvalidBridgeTransfer);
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
        Ok(OptionOutcome::BridgeBacking { asset, backed })
    }

    fn set_target_status(
        &mut self,
        target: TargetId,
        close_only: bool,
        reason: &str,
        seq: u64,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        if reason.len() > MAX_REASON_TEXT {
            return Err(OptionErrorCode::InvalidOrder);
        }
        if !self
            .contracts
            .values()
            .any(|spec| spec.target == target && spec.status != ContractStatus::Delisted)
        {
            // A retired contract's target is gone. Ignore a late gate write
            // instead of recreating an orphan entry after delist/pruning.
            return Ok(OptionOutcome::TargetStatus { target, close_only });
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
        Ok(OptionOutcome::TargetStatus { target, close_only })
    }

    fn risk_is_stale(&self, spec: &OptionContractSpec, _seq: u64) -> bool {
        // Freshness is enforced at placement where `now_ms` is replicated.
        // Reads treat a missing checkpoint as stale.
        !self.risk_checkpoints.contains_key(&spec.underlying_id)
    }
}

impl OptionState {
    /// Full margin quote for a prospective order. Used by the BFF ticket,
    /// placement and amend paths. Pricing and stress values come from the
    /// replicated checkpoint.
    #[allow(clippy::too_many_arguments)]
    pub fn margin_quote(
        &self,
        user: UserId,
        contract: ContractId,
        side: OrderSide,
        price: Fixed,
        volume: Fixed,
        reduce_only: bool,
        margin_mode: MarginMode,
        requested_leverage: u32,
        now_ms: u64,
    ) -> Result<OptionMarginQuote, OptionErrorCode> {
        let spec = self
            .contracts
            .get(&contract)
            .ok_or(OptionErrorCode::UnknownContract)?;
        self.quote_for(
            user,
            spec,
            side,
            price,
            volume,
            reduce_only,
            margin_mode,
            requested_leverage,
            now_ms,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn quote_for(
        &self,
        user: UserId,
        spec: &OptionContractSpec,
        side: OrderSide,
        price: Fixed,
        volume: Fixed,
        reduce_only: bool,
        margin_mode: MarginMode,
        requested_leverage: u32,
        now_ms: u64,
    ) -> Result<OptionMarginQuote, OptionErrorCode> {
        self.quote_for_excluding(
            user,
            spec,
            side,
            price,
            volume,
            reduce_only,
            margin_mode,
            requested_leverage,
            now_ms,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn quote_for_excluding(
        &self,
        user: UserId,
        spec: &OptionContractSpec,
        side: OrderSide,
        price: Fixed,
        volume: Fixed,
        reduce_only: bool,
        margin_mode: MarginMode,
        requested_leverage: u32,
        now_ms: u64,
        exclude_order: Option<OrderId>,
    ) -> Result<OptionMarginQuote, OptionErrorCode> {
        if price <= Fixed::ZERO
            || volume <= Fixed::ZERO
            || volume < spec.min_order
            || volume > spec.max_order
            || !price.is_multiple_of(spec.price_tick)
            || !volume.is_multiple_of(spec.qty_step)
        {
            return Err(OptionErrorCode::InvalidOrder);
        }
        let policy = self.risk_policies.get(&spec.underlying_id).cloned();
        let cap = policy
            .as_ref()
            .map_or(spec.max_leverage, |policy| policy.leverage_cap(margin_mode))
            .min(spec.max_leverage)
            .max(1);
        let leverage = if requested_leverage == 0 {
            cap
        } else {
            requested_leverage
        };
        if leverage > cap || leverage == 0 {
            return Err(OptionErrorCode::LeverageAboveCap);
        }

        let multiplier = spec.contract_multiplier;
        let premium = price * multiplier * volume;
        let fee_rate = spec
            .maker_fee_rate
            .max(spec.taker_fee_rate)
            .max(Fixed::ZERO);
        let fee = premium * fee_rate;

        let position = self.positions.get(&(user, spec.contract_id));
        let current_size = position.map_or(Fixed::ZERO, |position| position.size);
        let delta = Fixed::from_raw(side.sign() * volume.raw());
        let projected = current_size + delta;
        if projected.abs() > spec.max_position {
            return Err(OptionErrorCode::PositionLimit);
        }
        if reduce_only {
            // Reduce-only is a side-specific close, not a general "volume <=
            // position" allowance: a reduce-only buy cannot add to a long.
            let reducing = (current_size.raw() > 0 && side == OrderSide::Sell)
                || (current_size.raw() < 0 && side == OrderSide::Buy);
            if !reducing {
                return Err(OptionErrorCode::InvalidOrder);
            }
            let reserved =
                self.reserved_reduce_volume_excluding(user, spec.contract_id, side, exclude_order);
            let closable = position.map_or(Fixed::ZERO, |position| position.abs_size()) - reserved;
            if volume > closable {
                return Err(OptionErrorCode::InvalidOrder);
            }
        }

        let mut risk_epoch = 0;
        let mut im_per_contract = Fixed::ZERO;
        let mut mm_per_contract = Fixed::ZERO;
        let mut notional = Fixed::ZERO;
        let underlying_price;
        let mark;
        if let Some(policy) = &policy {
            let checkpoint = self
                .risk_checkpoints
                .get(&spec.underlying_id)
                .ok_or(OptionErrorCode::RiskCheckpointMissing)?;
            let age = now_ms.saturating_sub(checkpoint.ts_ms);
            if age > policy.max_risk_age_ms
                || checkpoint.ts_ms > now_ms.saturating_add(policy.max_risk_age_ms)
            {
                // A stale checkpoint blocks new short risk. A paid-in-full
                // buy and a reduce-only order do not need one.
                if side == OrderSide::Sell && !reduce_only {
                    return Err(OptionErrorCode::StaleRisk);
                }
            }
            risk_epoch = checkpoint.epoch;
            underlying_price = checkpoint.underlying_price;
            mark = checkpoint.mark(spec.contract_id);
            if let Some(mark) = mark {
                let (im, mm, per_contract_notional) =
                    stress_margin_terms(policy, spec, checkpoint, mark, i128::from(leverage));
                im_per_contract = im;
                mm_per_contract = mm;
                notional = per_contract_notional * volume;
            }
        } else if side == OrderSide::Sell && !reduce_only {
            return Err(OptionErrorCode::InvalidRiskPolicy);
        } else {
            underlying_price = spec.strike;
            mark = None;
        }
        if side == OrderSide::Sell && !reduce_only && mark.is_none() {
            return Err(OptionErrorCode::InvalidRiskCheckpoint);
        }

        // A close-only/liquidating account may only cancel or reduce; new
        // opening orders (including paid-in-full buys) are refused.
        if !reduce_only
            && let Some(policy) = &policy
            && let Some(account) = self.account_risk(user, spec.contract_id)
            && account.health <= policy.close_only_health
        {
            return Err(OptionErrorCode::AccountCloseOnly);
        }

        if side == OrderSide::Sell && !reduce_only && notional > Fixed::ZERO {
            if let Some(policy) = &policy
                && policy.max_short_notional_per_account > Fixed::ZERO
            {
                let mut short_notional = Fixed::ZERO;
                for (_, id) in self
                    .user_positions
                    .range((user, 0)..=(user, ContractId::MAX))
                {
                    let Some(existing) = self.positions.get(&(user, *id)) else {
                        continue;
                    };
                    if !existing.is_short() {
                        continue;
                    }
                    let Some(other) = self.contracts.get(id) else {
                        continue;
                    };
                    if other.underlying_id == spec.underlying_id {
                        short_notional +=
                            existing.notional(underlying_price, other.strike, multiplier);
                    }
                }
                if short_notional + notional > policy.max_short_notional_per_account {
                    return Err(OptionErrorCode::PositionLimit);
                }
            }
            if let Some(policy) = &policy
                && policy.max_short_contracts_per_contract > Fixed::ZERO
            {
                let mut short_contracts = Fixed::ZERO;
                for (_, owner) in self
                    .contract_positions
                    .range((spec.contract_id, 0)..=(spec.contract_id, UserId::MAX))
                {
                    let Some(existing) = self.positions.get(&(*owner, spec.contract_id)) else {
                        continue;
                    };
                    if existing.is_short() {
                        short_contracts += existing.abs_size();
                    }
                }
                if short_contracts + volume > policy.max_short_contracts_per_contract {
                    return Err(OptionErrorCode::PositionLimit);
                }
            }
            if let Some(policy) = &policy
                && policy.max_open_interest_per_contract > Fixed::ZERO
            {
                let mut longs = Fixed::ZERO;
                let mut shorts = Fixed::ZERO;
                for (_, owner) in self
                    .contract_positions
                    .range((spec.contract_id, 0)..=(spec.contract_id, UserId::MAX))
                {
                    let Some(existing) = self.positions.get(&(*owner, spec.contract_id)) else {
                        continue;
                    };
                    if !existing.is_open() {
                        continue;
                    }
                    if existing.size.raw() > 0 {
                        longs += existing.size;
                    } else {
                        shorts += existing.abs_size();
                    }
                }
                // Open interest is the maximum of the two sides, not their
                // sum: a matched long and short are the same contract, and a
                // lone position still counts once against clearing.
                let projected = match side {
                    OrderSide::Buy => (longs + volume).max(shorts),
                    OrderSide::Sell => longs.max(shorts + volume),
                };
                if projected > policy.max_open_interest_per_contract {
                    return Err(OptionErrorCode::PositionLimit);
                }
            }
        }

        let required_hold = match (side, reduce_only) {
            (OrderSide::Buy, _) => premium + fee,
            (OrderSide::Sell, true) => fee,
            (OrderSide::Sell, false) => im_per_contract * volume + fee,
        };
        let available = self.available(user, spec.settlement_asset);
        let per_contract_hold = match (side, reduce_only) {
            (OrderSide::Buy, _) => (price * multiplier) * (Fixed::from_units(1) + fee_rate),
            (OrderSide::Sell, true) => fee_rate * price * multiplier,
            (OrderSide::Sell, false) => im_per_contract + fee_rate * price * multiplier,
        };
        let max_contracts = if per_contract_hold > Fixed::ZERO {
            (available / per_contract_hold).floor_to_multiple(spec.qty_step)
        } else {
            spec.max_order
        }
        .min(spec.max_order);
        let effective_leverage = if required_hold > Fixed::ZERO {
            (price * multiplier * volume) / required_hold
        } else {
            Fixed::ZERO
        };

        Ok(OptionMarginQuote {
            user,
            contract: spec.contract_id,
            side,
            contracts: volume,
            premium,
            notional,
            initial_margin: im_per_contract * volume,
            maintenance_margin: mm_per_contract * volume,
            fee,
            required_hold,
            effective_leverage,
            max_contracts: max_contracts.max(Fixed::ZERO),
            risk_epoch,
            available,
            seq: self.seq,
        })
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
        margin_mode: MarginMode,
        requested_leverage: u32,
        expected_risk_epoch: u64,
        max_initial_margin: Fixed,
        reduce_only: bool,
        hold_id: HoldId,
        now_ms: u64,
        engine_order: &Order,
        client_order_id: Option<&str>,
        seq: u64,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        if let Some(existing_id) = self.client_keys.get(&(user, client_key)) {
            let existing = self
                .orders
                .get(existing_id)
                .ok_or(OptionErrorCode::DuplicateClientKey)?;
            if existing.contract == contract
                && existing.side == side
                && existing.price == price
                && existing.volume == volume
                && existing.reduce_only == reduce_only
                && existing.margin_mode == margin_mode
                && existing.requested_leverage == requested_leverage
            {
                if let Some(raw) = client_order_id.filter(|raw| !raw.is_empty()) {
                    match self.client_order_ids.get(existing_id) {
                        Some(stored) if stored != raw => {
                            return Err(OptionErrorCode::DuplicateClientKey);
                        }
                        None => {
                            self.client_order_ids.insert(*existing_id, raw.to_string());
                        }
                        Some(_) => {}
                    }
                }
                let view = self.account_view(user, self.settlement_asset(contract));
                return Ok(OptionOutcome::Intent {
                    order_id: *existing_id,
                    hold_id: existing.hold_id,
                    state: existing.state,
                    available: view.available,
                    held: view.held,
                });
            }
            return Err(OptionErrorCode::DuplicateClientKey);
        }
        if self.orders.contains_key(&order_id) {
            return Err(OptionErrorCode::InvalidOrder);
        }
        let spec = self
            .contracts
            .get(&contract)
            .ok_or(OptionErrorCode::UnknownContract)?
            .clone();
        self.check_entry_gates(&spec, reduce_only, now_ms)?;
        self.check_engine_order(&spec, side, price, volume, engine_order)?;

        let quote = self.quote_for(
            user,
            &spec,
            side,
            price,
            volume,
            reduce_only,
            margin_mode,
            requested_leverage,
            now_ms,
        )?;
        if expected_risk_epoch != 0
            && side == OrderSide::Sell
            && !reduce_only
            && (expected_risk_epoch > quote.risk_epoch
                || quote.risk_epoch.saturating_sub(expected_risk_epoch) > RISK_EPOCH_ACCEPT_WINDOW)
        {
            // A bounded window lets a human-paced quote/submit cycle survive
            // the pricer's periodic epoch advance while still rejecting a
            // stale or future quote. The quote is recomputed at apply time
            // with the current checkpoint; `max_initial_margin` still caps any
            // margin increase. Buys are paid in full and reduce-only orders
            // add no risk, so neither depends on the checkpoint epoch.
            return Err(OptionErrorCode::StaleRisk);
        }
        if max_initial_margin > Fixed::ZERO && quote.initial_margin > max_initial_margin {
            return Err(OptionErrorCode::QuoteExceeded);
        }
        if quote.required_hold > Fixed::ZERO {
            if hold_id == 0 {
                return Err(OptionErrorCode::InvalidOrder);
            }
            let asset = spec.settlement_asset;
            if self.available(user, asset) < quote.required_hold {
                return Err(OptionErrorCode::InsufficientCollateral);
            }
            self.adjust_user_available(user, asset, -quote.required_hold);
            self.adjust_user_held(user, asset, quote.required_hold);
            self.holds.insert(
                hold_id,
                Hold {
                    id: hold_id,
                    user,
                    asset,
                    amount: quote.required_hold,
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
            margin_mode,
            requested_leverage,
            risk_epoch: quote.risk_epoch,
            im_per_contract: quote.initial_margin / volume,
            mm_per_contract: quote.maintenance_margin / volume,
            max_initial_margin,
            hold_id,
            hold_asset: spec.settlement_asset,
            hold_amount: quote.required_hold,
            state: OrderState::PendingSubmit,
            cancel_pending: false,
            pending_amend: None,
            engine_id: None,
            engine_sequence: None,
            engine_order: *engine_order,
            created_seq: seq,
            updated_seq: seq,
        };
        self.orders.insert(order_id, order);
        self.index_new_order(&order);
        self.orders_recent.insert((seq, order_id));
        self.client_keys.insert((user, client_key), order_id);
        if let Some(raw) = client_order_id.filter(|raw| !raw.is_empty()) {
            self.client_order_ids.insert(order_id, raw.to_string());
        }
        self.user_orders
            .entry(user)
            .or_default()
            .insert((seq, order_id));
        if reduce_only {
            *self
                .reduce_reserved
                .entry((user, contract, side))
                .or_insert(Fixed::ZERO) += volume;
        }
        self.push_outbox(order_id, OutboxKind::Submit, OutboxState::Pending, seq);
        let view = self.account_view(user, spec.settlement_asset);
        Ok(OptionOutcome::Intent {
            order_id,
            hold_id,
            state: OrderState::PendingSubmit,
            available: view.available,
            held: view.held,
        })
    }

    fn check_engine_order(
        &self,
        spec: &OptionContractSpec,
        side: OrderSide,
        price: Fixed,
        volume: Fixed,
        engine_order: &Order,
    ) -> Result<(), OptionErrorCode> {
        let engine_side = match side {
            OrderSide::Buy => matchengine_raft::order_book::OrderSide::Buy,
            OrderSide::Sell => matchengine_raft::order_book::OrderSide::Sell,
        };
        if engine_order.symbol_id != spec.symbol_id
            || engine_order.side != engine_side
            || engine_order.price != price
            || engine_order.volume != volume
        {
            return Err(OptionErrorCode::InvalidOrder);
        }
        Ok(())
    }

    fn settlement_asset(&self, contract: ContractId) -> AssetId {
        self.contracts
            .get(&contract)
            .map_or(0, |spec| spec.settlement_asset)
    }

    fn cancel_intent(
        &mut self,
        order_id: OrderId,
        seq: u64,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        let order = self
            .orders
            .get(&order_id)
            .copied()
            .ok_or(OptionErrorCode::UnknownOrder)?;
        if order.state.is_terminal() {
            return self.intent_outcome(order);
        }
        if order.pending_amend.is_some() {
            let maybe_dispatched = self
                .outbox
                .get(&(order_id, OutboxKind::Amend))
                .is_some_and(|record| record.state != OutboxState::Pending || record.attempts > 0);
            if !maybe_dispatched {
                self.reject_amend(order_id, seq)?;
            }
        }
        let order = self
            .orders
            .get(&order_id)
            .copied()
            .ok_or(OptionErrorCode::UnknownOrder)?;
        if !order.cancel_pending {
            if let Some(order) = self.orders.get_mut(&order_id) {
                order.cancel_pending = true;
                order.updated_seq = seq;
            }
            self.push_outbox(order_id, OutboxKind::Cancel, OutboxState::Pending, seq);
        }
        self.order_outcome(order_id)
    }

    fn amend_intent(
        &mut self,
        order_id: OrderId,
        new_price: Fixed,
        new_volume: Fixed,
        now_ms: u64,
        seq: u64,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        let order = self
            .orders
            .get(&order_id)
            .copied()
            .ok_or(OptionErrorCode::UnknownOrder)?;
        if order.state.is_terminal() {
            return Err(OptionErrorCode::UnknownOrder);
        }
        if order.pending_amend.is_some() {
            return Err(OptionErrorCode::AmendPending);
        }
        let spec = self
            .contracts
            .get(&order.contract)
            .ok_or(OptionErrorCode::UnknownContract)?
            .clone();
        // An amend can increase price/volume and therefore risk. Apply the
        // same contract/target/bridge/last-trade and quote gates as a new
        // placement; reduce-only orders may still amend during close-only.
        self.check_entry_gates(&spec, order.reduce_only, now_ms)?;
        let _quote = self.quote_for_excluding(
            order.user,
            &spec,
            order.side,
            new_price,
            new_volume,
            order.reduce_only,
            order.margin_mode,
            order.requested_leverage,
            now_ms,
            Some(order_id),
        )?;
        let fee_rate = spec
            .maker_fee_rate
            .max(spec.taker_fee_rate)
            .max(Fixed::ZERO);
        let premium = new_price * spec.contract_multiplier * new_volume;
        let fee = premium * fee_rate;
        let target_hold = match (order.side, order.reduce_only) {
            (OrderSide::Buy, _) => premium + fee,
            (OrderSide::Sell, true) => fee,
            (OrderSide::Sell, false) => order.im_per_contract * new_volume + fee,
        };
        let previous_hold = self
            .holds
            .get(&order.hold_id)
            .map_or(Fixed::ZERO, |hold| hold.amount);
        let delta_hold = target_hold - previous_hold;
        self.set_hold_amount(&order, target_hold)?;
        let pending = PendingAmend {
            new_price,
            new_volume,
            target_hold,
            previous_price: order.price,
            previous_volume: order.volume,
            previous_hold,
            delta_hold,
        };
        if let Some(order) = self.orders.get_mut(&order_id) {
            order.pending_amend = Some(pending);
            order.updated_seq = seq;
        }
        self.push_outbox(order_id, OutboxKind::Amend, OutboxState::Pending, seq);
        self.order_outcome(order_id)
    }

    /// Sets an order's hold to `target`, moving the delta to/from available.
    fn set_hold_amount(
        &mut self,
        order: &OrderIntent,
        target: Fixed,
    ) -> Result<(), OptionErrorCode> {
        if target < Fixed::ZERO {
            return Err(OptionErrorCode::InvalidOrder);
        }
        let current = self
            .holds
            .get(&order.hold_id)
            .map_or(Fixed::ZERO, |hold| hold.amount);
        let delta = target - current;
        if delta > Fixed::ZERO {
            if order.hold_id == 0 || self.available(order.user, order.hold_asset) < delta {
                return Err(OptionErrorCode::InsufficientCollateral);
            }
            self.adjust_user_available(order.user, order.hold_asset, -delta);
            self.adjust_user_held(order.user, order.hold_asset, delta);
        } else if delta < Fixed::ZERO {
            let release = -delta;
            self.adjust_user_held(order.user, order.hold_asset, -release);
            self.adjust_user_available(order.user, order.hold_asset, release);
        }
        if target == Fixed::ZERO {
            self.holds.remove(&order.hold_id);
        } else {
            self.holds.insert(
                order.hold_id,
                Hold {
                    id: order.hold_id,
                    user: order.user,
                    asset: order.hold_asset,
                    amount: target,
                },
            );
        }
        Ok(())
    }

    fn bind_order(
        &mut self,
        order_id: OrderId,
        engine_id: u64,
        engine_sequence: u64,
        seq: u64,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        let order = self
            .orders
            .get(&order_id)
            .copied()
            .ok_or(OptionErrorCode::UnknownOrder)?;
        if let (Some(existing_id), Some(existing_sequence)) =
            (order.engine_id, order.engine_sequence)
            && existing_id == engine_id
            && existing_sequence == engine_sequence
        {
            self.mark_outbox(order_id, OutboxKind::Submit, OutboxState::Done);
            return Ok(OptionOutcome::Bound {
                order_id,
                engine_sequence,
            });
        }
        let spec = self
            .contracts
            .get(&order.contract)
            .ok_or(OptionErrorCode::UnknownContract)?;
        if let Some(existing) = self.sequence_orders.get(&(spec.target, engine_sequence))
            && *existing != order_id
        {
            return Err(OptionErrorCode::UnknownSequence);
        }
        if order.state.is_terminal() {
            // A late bind must not reopen a cancelled/expired/filled order;
            // keep the new sequence resolvable for late engine events.
            self.sequence_orders
                .insert((spec.target, engine_sequence), order_id);
            self.mark_outbox(order_id, OutboxKind::Submit, OutboxState::Done);
            return Ok(OptionOutcome::Bound {
                order_id,
                engine_sequence,
            });
        }
        self.sequence_orders
            .insert((spec.target, engine_sequence), order_id);
        if let Some(order) = self.orders.get_mut(&order_id) {
            order.engine_id = Some(engine_id);
            order.engine_sequence = Some(engine_sequence);
            order.state = if order.open_volume() <= Fixed::ZERO {
                OrderState::Filled
            } else if order.filled_volume > Fixed::ZERO {
                OrderState::PartiallyFilled
            } else if matches!(order.state, OrderState::PendingSubmit | OrderState::Unknown) {
                OrderState::Open
            } else {
                order.state
            };
            order.updated_seq = seq;
        }
        self.sync_open_order_index(order_id);
        self.mark_outbox(order_id, OutboxKind::Submit, OutboxState::Done);
        Ok(OptionOutcome::Bound {
            order_id,
            engine_sequence,
        })
    }

    fn ack_amend_dispatch(&mut self, order_id: OrderId) -> Result<OptionOutcome, OptionErrorCode> {
        self.orders
            .get(&order_id)
            .ok_or(OptionErrorCode::UnknownOrder)?;
        self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
        self.order_outcome(order_id)
    }

    fn ack_amend_dispatch_at(
        &mut self,
        order_id: OrderId,
        engine_sequence: u64,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        let order = self
            .orders
            .get(&order_id)
            .copied()
            .ok_or(OptionErrorCode::UnknownOrder)?;
        if order.pending_amend.is_some()
            && !order.state.is_terminal()
            && order.engine_sequence != Some(engine_sequence)
        {
            let target = self
                .contracts
                .get(&order.contract)
                .ok_or(OptionErrorCode::UnknownContract)?
                .target;
            if self
                .sequence_orders
                .get(&(target, engine_sequence))
                .is_some_and(|existing| *existing != order_id)
            {
                return Err(OptionErrorCode::UnknownSequence);
            }
            // Keep the old sequence binding resolvable until the ordered
            // `Amended` event removes it, so a fill ordered before the amend
            // still applies to this order.
            self.sequence_orders
                .insert((target, engine_sequence), order_id);
            if let Some(stored) = self.orders.get_mut(&order_id) {
                stored.engine_sequence = Some(engine_sequence);
            }
        }
        self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
        self.order_outcome(order_id)
    }

    fn confirm_amend(
        &mut self,
        order_id: OrderId,
        seq: u64,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        let order = self
            .orders
            .get(&order_id)
            .copied()
            .ok_or(OptionErrorCode::UnknownOrder)?;
        let Some(pending) = order.pending_amend else {
            // A full fill clears the pending terms when it terminates the
            // order. A late amend confirmation is a no-op, not an error.
            if order.state.is_terminal() {
                self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
                return self.order_outcome(order_id);
            }
            return Err(OptionErrorCode::NoPendingAmend);
        };
        // A fill or cancel can win the race before the amend confirmation.
        // Keep the terminal order's executed terms and just retire the amend.
        if order.state.is_terminal() {
            if let Some(order) = self.orders.get_mut(&order_id) {
                order.pending_amend = None;
                order.updated_seq = seq;
            }
            self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
            return self.order_outcome(order_id);
        }
        // A fill ordered before the amend may have consumed part of the old
        // hold; reconcile the remaining hold to the amended open-volume target.
        self.set_hold_amount(&order, pending.target_hold)?;
        if let Some(order) = self.orders.get_mut(&order_id) {
            order.price = pending.new_price;
            order.volume = order.filled_volume + pending.new_volume;
            order.pending_amend = None;
            order.updated_seq = seq;
            order.state = if order.open_volume() <= Fixed::ZERO {
                OrderState::Filled
            } else if order.filled_volume > Fixed::ZERO {
                OrderState::PartiallyFilled
            } else {
                OrderState::Open
            };
        }
        self.sync_open_order_index(order_id);
        self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
        self.order_outcome(order_id)
    }

    fn reject_amend(
        &mut self,
        order_id: OrderId,
        seq: u64,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        let order = self
            .orders
            .get(&order_id)
            .copied()
            .ok_or(OptionErrorCode::UnknownOrder)?;
        let Some(pending) = order.pending_amend else {
            return Err(OptionErrorCode::NoPendingAmend);
        };
        self.set_hold_amount(&order, pending.previous_hold)?;
        if let Some(order) = self.orders.get_mut(&order_id) {
            order.pending_amend = None;
            order.updated_seq = seq;
        }
        self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
        self.order_outcome(order_id)
    }

    fn reject_cancel_intent(
        &mut self,
        order_id: OrderId,
        seq: u64,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        let order = self
            .orders
            .get(&order_id)
            .copied()
            .ok_or(OptionErrorCode::UnknownOrder)?;
        if !order.state.is_terminal()
            && let Some(current) = self.orders.get_mut(&order_id)
        {
            current.cancel_pending = false;
            current.updated_seq = seq;
        }
        self.mark_outbox(order_id, OutboxKind::Cancel, OutboxState::Dead);
        self.order_outcome(order_id)
    }

    fn terminate_by_command(
        &mut self,
        order_id: OrderId,
        state: OrderState,
        seq: u64,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        let order = self
            .orders
            .get(&order_id)
            .copied()
            .ok_or(OptionErrorCode::UnknownOrder)?;
        if order.state.is_terminal() {
            return self.intent_outcome(order);
        }
        self.terminate_order(order_id, state, seq);
        self.order_outcome(order_id)
    }

    fn terminate_order(&mut self, order_id: OrderId, state: OrderState, seq: u64) {
        let Some(mut order) = self.orders.get(&order_id).copied() else {
            return;
        };
        self.release_hold(&order);
        let open_volume = order.open_volume();
        order.state = state;
        order.cancel_pending = false;
        order.pending_amend = None;
        order.updated_seq = seq;
        if order.reduce_only {
            let key = (order.user, order.contract, order.side);
            if let Some(reserved) = self.reduce_reserved.get_mut(&key) {
                *reserved -= open_volume;
                if *reserved <= Fixed::ZERO {
                    self.reduce_reserved.remove(&key);
                }
            }
        }
        self.orders.insert(order_id, order);
        self.sync_open_order_index(order_id);
        for kind in [OutboxKind::Submit, OutboxKind::Cancel, OutboxKind::Amend] {
            self.mark_outbox(order_id, kind, OutboxState::Done);
        }
        self.record_terminal_order(order_id);
    }

    fn release_hold(&mut self, order: &OrderIntent) {
        let Some(hold) = self.holds.remove(&order.hold_id) else {
            return;
        };
        if hold.amount > Fixed::ZERO {
            self.adjust_user_held(hold.user, hold.asset, -hold.amount);
            self.adjust_user_available(hold.user, hold.asset, hold.amount);
        }
    }

    pub fn reserved_reduce_volume(
        &self,
        user: UserId,
        contract: ContractId,
        side: OrderSide,
    ) -> Fixed {
        self.reduce_reserved
            .get(&(user, contract, side))
            .copied()
            .unwrap_or(Fixed::ZERO)
    }

    fn reserved_reduce_volume_excluding(
        &self,
        user: UserId,
        contract: ContractId,
        side: OrderSide,
        exclude_order: Option<OrderId>,
    ) -> Fixed {
        let mut reserved = self.reserved_reduce_volume(user, contract, side);
        if let Some(order_id) = exclude_order
            && let Some(order) = self.orders.get(&order_id)
            && !order.state.is_terminal()
            && order.user == user
            && order.contract == contract
            && order.side == side
            && order.reduce_only
        {
            reserved -= order.open_volume();
        }
        reserved.max(Fixed::ZERO)
    }

    /// Shared contract/target/bridge/last-trade gate for placements and
    /// risk-increasing amends.
    fn check_entry_gates(
        &self,
        spec: &OptionContractSpec,
        reduce_only: bool,
        now_ms: u64,
    ) -> Result<(), OptionErrorCode> {
        if !(spec.status.accepts_new_risk() || (reduce_only && spec.status.accepts_reduction())) {
            return Err(OptionErrorCode::ContractNotTrading);
        }
        if self.target_closed(spec.target) && !reduce_only {
            return Err(OptionErrorCode::TargetClosed);
        }
        if !reduce_only && !self.bridge_backed(spec.settlement_asset) {
            return Err(OptionErrorCode::BridgeNotBacked);
        }
        if now_ms >= spec.last_trade_ts && !reduce_only {
            return Err(OptionErrorCode::ContractNotTrading);
        }
        Ok(())
    }

    fn intent_outcome(&self, order: OrderIntent) -> Result<OptionOutcome, OptionErrorCode> {
        let view = self.account_view(order.user, order.hold_asset);
        Ok(OptionOutcome::Intent {
            order_id: order.id,
            hold_id: order.hold_id,
            state: order.state,
            available: view.available,
            held: view.held,
        })
    }

    fn order_outcome(&self, order_id: OrderId) -> Result<OptionOutcome, OptionErrorCode> {
        let order = self
            .orders
            .get(&order_id)
            .copied()
            .ok_or(OptionErrorCode::UnknownOrder)?;
        self.intent_outcome(order)
    }
}

/// Rounds a positive fixed value up to the next whole unit.
fn ceil_unit(value: Fixed) -> Fixed {
    let unit = Fixed::from_units(1).raw();
    let raw = value.raw();
    if raw <= 0 {
        return Fixed::ZERO;
    }
    let units = raw.div_euclid(unit) + i128::from(raw.rem_euclid(unit) != 0);
    Fixed::from_units(units)
}

/// Stress-based IM/MM per contract from the latest replicated checkpoint.
/// Both the prospective-order quote and the existing-position account risk use
/// this one formula; returns `(im, mm, per_contract_notional)`.
fn stress_margin_terms(
    policy: &OptionRiskPolicy,
    spec: &OptionContractSpec,
    checkpoint: &OptionRiskCheckpoint,
    mark: OptionMark,
    leverage: i128,
) -> (Fixed, Fixed, Fixed) {
    let per_contract_notional =
        checkpoint.underlying_price.max(spec.strike) * spec.contract_multiplier;
    let im = ceil_unit(
        policy.im_buffer
            * mark
                .stress_im_per_contract
                .max(policy.im_floor_rate * per_contract_notional)
                .max(per_contract_notional / Fixed::from_units(leverage)),
    );
    let mm = ceil_unit(
        policy.mm_buffer
            * mark
                .stress_mm_per_contract
                .max(policy.mm_floor_rate * per_contract_notional),
    );
    (im, mm, per_contract_notional)
}

impl OptionState {
    fn apply_events(
        &mut self,
        target: TargetId,
        engine_id: u64,
        events: &[OptionEvent],
        _seq: u64,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        let mut cursor = self.engine_cursor(target, engine_id);
        let mut applied = 0u32;
        let mut skipped = 0u32;
        for event in events {
            if cursor.is_some_and(|current| event_id_le(event.event_id, current)) {
                skipped += 1;
                continue;
            }
            match event.kind {
                OptionEventKind::Fill => {
                    if event.volume <= Fixed::ZERO
                        || self.seen_fills.contains(&(
                            target,
                            event.event_id.log_index,
                            event.event_id.ordinal,
                        ))
                    {
                        skipped += 1;
                    } else if self.apply_fill(target, event)? {
                        self.record_seen_fill((
                            target,
                            event.event_id.log_index,
                            event.event_id.ordinal,
                        ));
                        applied += 1;
                    } else {
                        // A late fill for a settled/delisted contract or an
                        // already-exhausted taker is ignored, not applied.
                        skipped += 1;
                    }
                }
                OptionEventKind::Rested => {
                    if let Some(order_id) = self
                        .sequence_orders
                        .get(&(target, event.order_sequence))
                        .copied()
                        && let Some(order) = self.orders.get_mut(&order_id)
                    {
                        if !order.state.is_terminal() {
                            order.state = if order.filled_volume >= order.volume {
                                OrderState::Filled
                            } else if event.volume > Fixed::ZERO {
                                OrderState::Open
                            } else {
                                order.state
                            };
                        }
                        self.sync_open_order_index(order_id);
                        applied += 1;
                    } else {
                        skipped += 1;
                    }
                }
                OptionEventKind::Cancelled => {
                    if self.terminate_event_order(
                        target,
                        event.order_sequence,
                        OrderState::Cancelled,
                        event,
                    ) {
                        applied += 1;
                    } else {
                        skipped += 1;
                    }
                }
                OptionEventKind::Expired => {
                    if self.terminate_event_order(
                        target,
                        event.order_sequence,
                        OrderState::Expired,
                        event,
                    ) {
                        applied += 1;
                    } else {
                        skipped += 1;
                    }
                }
                OptionEventKind::Rejected => {
                    // A rejected amend/cancel event references the resting
                    // order's existing sequence, and the engine leaves that
                    // order live (for example `amend_would_cross` or a cancel
                    // that found no order). A rejected placement's sequence is
                    // never bound yet. All three are settled by the
                    // dispatcher's replicated command (`RejectAmend`,
                    // `CancelOptionOrder` or `RejectOptionOrder`) from the same
                    // engine response; terminating the resting order here
                    // would orphan it in the engine book with its hold gone.
                    skipped += 1;
                }
                OptionEventKind::Amended => {
                    if self.apply_amended_event(target, event)? {
                        applied += 1;
                    } else {
                        skipped += 1;
                    }
                }
                OptionEventKind::Triggered => {
                    skipped += 1;
                }
            }
            cursor = Some(cursor.map_or(event.event_id, |current| {
                if event_id_le(current, event.event_id) {
                    event.event_id
                } else {
                    current
                }
            }));
        }
        if let Some(cursor) = cursor {
            self.engine_cursors.insert((target, engine_id), cursor);
        }
        Ok(OptionOutcome::Ingested {
            applied,
            skipped,
            cursor: cursor.unwrap_or(EventId {
                log_index: 0,
                ordinal: 0,
            }),
        })
    }

    fn terminate_event_order(
        &mut self,
        target: TargetId,
        sequence: u64,
        state: OrderState,
        event: &OptionEvent,
    ) -> bool {
        let Some(order_id) = self.sequence_orders.get(&(target, sequence)).copied() else {
            return false;
        };
        let Some(order) = self.orders.get(&order_id).copied() else {
            return false;
        };
        if order.state.is_terminal() {
            return true;
        }
        self.terminate_order(
            order_id,
            state,
            order.updated_seq.max(event.event_id.log_index),
        );
        true
    }

    fn apply_amended_event(
        &mut self,
        target: TargetId,
        event: &OptionEvent,
    ) -> Result<bool, OptionErrorCode> {
        let order_id = event
            .previous_sequence
            .and_then(|sequence| self.sequence_orders.get(&(target, sequence)).copied())
            .or_else(|| {
                self.sequence_orders
                    .get(&(target, event.order_sequence))
                    .copied()
            });
        let Some(order_id) = order_id else {
            return Ok(false);
        };
        let Some(mut order) = self.orders.get(&order_id).copied() else {
            return Ok(false);
        };
        for previous in [event.previous_sequence, order.engine_sequence]
            .into_iter()
            .flatten()
        {
            if previous != event.order_sequence
                && self.sequence_orders.get(&(target, previous)) == Some(&order_id)
            {
                self.sequence_orders.remove(&(target, previous));
            }
        }
        self.sequence_orders
            .insert((target, event.order_sequence), order_id);
        if order.state.is_terminal() {
            // The fill/cancel already superseded this amend. Advance the
            // cursor and retire the outbox without reopening or repricing.
            order.pending_amend = None;
            order.engine_sequence = Some(event.order_sequence);
            order.updated_seq = event.event_id.log_index;
            self.orders.insert(order_id, order);
            self.sync_open_order_index(order_id);
            self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
            return Ok(true);
        }
        if let Some(pending) = order.pending_amend {
            // A fill ordered before the amend may have consumed part of the
            // old hold; reconcile it to the amended open-volume target.
            self.set_hold_amount(&order, pending.target_hold)?;
            order.price = pending.new_price;
            order.volume = order.filled_volume + pending.new_volume;
            order.pending_amend = None;
        } else {
            order.price = event.price;
            order.volume = order.filled_volume + event.volume;
        }
        order.engine_sequence = Some(event.order_sequence);
        order.updated_seq = event.event_id.log_index;
        order.state = if order.filled_volume >= order.volume {
            OrderState::Filled
        } else if order.filled_volume > Fixed::ZERO {
            OrderState::PartiallyFilled
        } else {
            OrderState::Open
        };
        self.orders.insert(order_id, order);
        self.sync_open_order_index(order_id);
        self.mark_outbox(order_id, OutboxKind::Amend, OutboxState::Done);
        Ok(true)
    }

    /// Returns `true` when the fill changed ledger state, `false` when it was
    /// ignored (terminal contract or already-exhausted taker).
    fn apply_fill(
        &mut self,
        target: TargetId,
        event: &OptionEvent,
    ) -> Result<bool, OptionErrorCode> {
        let taker_id = self
            .sequence_orders
            .get(&(target, event.order_sequence))
            .copied()
            .ok_or(OptionErrorCode::UnknownSequence)?;
        let maker_id = match event.counterparty_sequence {
            Some(sequence) => Some(
                self.sequence_orders
                    .get(&(target, sequence))
                    .copied()
                    .ok_or(OptionErrorCode::UnknownSequence)?,
            ),
            None => None,
        };
        let taker = self
            .orders
            .get(&taker_id)
            .copied()
            .ok_or(OptionErrorCode::UnknownOrder)?;
        let taker_qty = event.volume.min(taker.open_volume());
        if taker_qty <= Fixed::ZERO {
            return Ok(false);
        }

        let (buyer_id, buyer_is_taker, seller_id, seller_is_taker) = match event.side {
            OrderSide::Buy => (Some(taker_id), true, maker_id, false),
            OrderSide::Sell => (maker_id, false, Some(taker_id), true),
        };
        let (buyer_fee, seller_fee) = if buyer_is_taker {
            (event.taker_fee, event.maker_fee)
        } else {
            (event.maker_fee, event.taker_fee)
        };
        let spec = self
            .contracts
            .get(&taker.contract)
            .ok_or(OptionErrorCode::UnknownContract)?;
        if matches!(
            spec.status,
            ContractStatus::Settled | ContractStatus::Delisted
        ) {
            // Settlement already fixed every position and paid every holder.
            // A late fill (a stale event page or a retried engine write) must
            // not reopen a position or move collateral after that boundary.
            return Ok(false);
        }
        let asset = spec.settlement_asset;
        let multiplier = spec.contract_multiplier;
        let premium = event.price * multiplier * taker_qty;
        let buyer_fee = buyer_fee * multiplier;
        let seller_fee = seller_fee * multiplier;
        let buyer_due = premium + buyer_fee;
        let seller_credit = premium - seller_fee;

        // Cash leg. A bound side pays from its own order hold (premium was
        // reserved there); an unknown side or a shortfall falls to clearing.
        let buyer_order = buyer_id.and_then(|id| self.orders.get(&id).copied());
        if let Some(order) = buyer_order {
            let paid = self.consume_order_funds(&order, buyer_due);
            if paid < buyer_due {
                self.clearing(asset).available -= buyer_due - paid;
            }
        } else {
            self.clearing(asset).available -= buyer_due;
        }
        if let Some(seller_id) = seller_id {
            let seller = self
                .orders
                .get(&seller_id)
                .copied()
                .ok_or(OptionErrorCode::UnknownOrder)?;
            self.adjust_user_available(seller.user, asset, seller_credit);
        } else {
            self.clearing(asset).available += seller_credit;
        }
        self.fee(asset).available += buyer_fee + seller_fee;

        // Position legs.
        let mut buyer_realized = Fixed::ZERO;
        let mut seller_realized = Fixed::ZERO;
        if let Some(order) = buyer_order {
            let (_, realized) = self.apply_position_side(
                order,
                event.price,
                taker_qty,
                true,
                event.event_id.log_index,
            )?;
            buyer_realized = realized;
        }
        if let Some(seller_id) = seller_id {
            let seller = self
                .orders
                .get(&seller_id)
                .copied()
                .ok_or(OptionErrorCode::UnknownOrder)?;
            let (_, realized) = self.apply_position_side(
                seller,
                event.price,
                taker_qty,
                false,
                event.event_id.log_index,
            )?;
            seller_realized = realized;
        }

        if buyer_is_taker {
            self.fill_order(taker_id, taker_qty, event.event_id.log_index);
        } else if let Some(id) = maker_id {
            self.fill_order(id, taker_qty, event.event_id.log_index);
        }
        if seller_is_taker {
            self.fill_order(taker_id, taker_qty, event.event_id.log_index);
        } else if let Some(id) = maker_id {
            self.fill_order(id, taker_qty, event.event_id.log_index);
        }
        let fill_time_ms = taker.engine_order.timestamp;
        let trade_id = option_trade_id(event.event_id);
        if let Some(order) = buyer_order {
            self.record_fill(OptionFillRecord {
                log_index: event.event_id.log_index,
                ordinal: event.event_id.ordinal,
                trade_id,
                order_id: order.id,
                counterparty_order_id: seller_id.unwrap_or(0),
                user: order.user,
                contract: order.contract,
                side: OrderSide::Buy,
                price: event.price,
                volume: taker_qty,
                notional: premium,
                fee: buyer_fee,
                fee_asset: asset,
                liquidity: if buyer_is_taker {
                    OptionLiquidity::Taker
                } else {
                    OptionLiquidity::Maker
                },
                realized_pnl: buyer_realized,
                time_ms: fill_time_ms,
                client_order_id: self.client_order_ids.get(&order.id).cloned(),
            });
        }
        if let Some(seller_id) = seller_id {
            let seller = self
                .orders
                .get(&seller_id)
                .copied()
                .ok_or(OptionErrorCode::UnknownOrder)?;
            self.record_fill(OptionFillRecord {
                log_index: event.event_id.log_index,
                ordinal: event.event_id.ordinal,
                trade_id,
                order_id: seller.id,
                counterparty_order_id: buyer_id.unwrap_or(0),
                user: seller.user,
                contract: seller.contract,
                side: OrderSide::Sell,
                price: event.price,
                volume: taker_qty,
                notional: premium,
                fee: seller_fee,
                fee_asset: asset,
                liquidity: if seller_is_taker {
                    OptionLiquidity::Taker
                } else {
                    OptionLiquidity::Maker
                },
                realized_pnl: seller_realized,
                time_ms: fill_time_ms,
                client_order_id: self.client_order_ids.get(&seller.id).cloned(),
            });
        }
        for order_id in [buyer_id, seller_id].into_iter().flatten() {
            if let Some(order) = self.orders.get(&order_id).copied() {
                self.push_user_event(
                    order.user,
                    order.contract,
                    Some(order.id),
                    OptionUserEventKind::Fill,
                    Some(*event),
                );
            }
        }
        Ok(true)
    }

    fn record_fill(&mut self, record: OptionFillRecord) {
        let key = (record.log_index, record.ordinal, record.order_id);
        let index_key = (record.user, record.contract);
        self.fill_records.insert(key, record);
        self.user_contract_fills
            .entry(index_key)
            .or_default()
            .insert(key);
        self.trim_fill_records();
    }

    fn trim_fill_records(&mut self) {
        while self.fill_records.len() > FILL_RECORD_LIMIT {
            let Some((key, record)) = self.fill_records.pop_first() else {
                break;
            };
            if let Some(ids) = self
                .user_contract_fills
                .get_mut(&(record.user, record.contract))
            {
                ids.remove(&key);
                if ids.is_empty() {
                    self.user_contract_fills
                        .remove(&(record.user, record.contract));
                }
            }
        }
    }

    /// Newest-first replicated fill history for one user and contract,
    /// optionally filtered by order id, minimum public trade id and time
    /// window (`time_ms` inclusive). `limit` is clamped to 1..=1000.
    #[allow(clippy::too_many_arguments)]
    pub fn fills_for_user_contract(
        &self,
        user: UserId,
        contract: ContractId,
        order_id: Option<OrderId>,
        from_id: Option<u64>,
        start_time: Option<u64>,
        end_time: Option<u64>,
        limit: usize,
    ) -> Vec<OptionFillRecord> {
        let Some(ids) = self.user_contract_fills.get(&(user, contract)) else {
            return Vec::new();
        };
        let limit = limit.clamp(1, 1_000);
        let mut rows = Vec::new();
        for key in ids.iter().rev() {
            let Some(record) = self.fill_records.get(key) else {
                continue;
            };
            if order_id.is_some_and(|wanted| wanted != record.order_id) {
                continue;
            }
            if from_id.is_some_and(|wanted| record.trade_id < wanted) {
                continue;
            }
            if start_time.is_some_and(|wanted| record.time_ms < wanted) {
                continue;
            }
            if end_time.is_some_and(|wanted| record.time_ms > wanted) {
                continue;
            }
            rows.push(record.clone());
            if rows.len() >= limit {
                break;
            }
        }
        rows
    }

    /// Consumes `amount` from an order's hold and then its available bucket.
    /// Returns the amount actually covered by the user.
    fn consume_order_funds(&mut self, order: &OrderIntent, amount: Fixed) -> Fixed {
        if amount <= Fixed::ZERO {
            return Fixed::ZERO;
        }
        let mut paid = self.take_hold(order, amount);
        if paid < amount {
            let remaining = amount - paid;
            let available = self.available(order.user, order.hold_asset);
            let take = available.min(remaining).max(Fixed::ZERO);
            self.adjust_user_available(order.user, order.hold_asset, -take);
            paid += take;
        }
        paid
    }

    fn adjust_contract_open(
        &mut self,
        contract: ContractId,
        old: Option<&OptionPosition>,
        new: Option<&OptionPosition>,
    ) {
        let open = |position: Option<&OptionPosition>| {
            position
                .filter(|position| position.is_open())
                .map_or((Fixed::ZERO, 0u64), |position| (position.abs_size(), 1))
        };
        let old = open(old);
        let new = open(new);
        if old == new {
            return;
        }
        let entry = self
            .contract_open
            .entry(contract)
            .or_insert((Fixed::ZERO, 0));
        entry.0 = entry.0 + new.0 - old.0;
        entry.1 = entry.1.saturating_add(new.1).saturating_sub(old.1);
        if entry.0 == Fixed::ZERO && entry.1 == 0 {
            self.contract_open.remove(&contract);
        }
    }

    fn apply_position_side(
        &mut self,
        order: OrderIntent,
        price: Fixed,
        qty: Fixed,
        buy: bool,
        seq: u64,
    ) -> Result<(Fixed, Fixed), OptionErrorCode> {
        let spec = self
            .contracts
            .get(&order.contract)
            .ok_or(OptionErrorCode::UnknownContract)?
            .clone();
        let asset = spec.settlement_asset;
        let multiplier = spec.contract_multiplier;
        let key = (order.user, order.contract);
        let old_position = self.positions.get(&key).copied();
        let mut position =
            old_position.unwrap_or_else(|| OptionPosition::empty(order.user, order.contract));
        if !position.is_open() && position.size == Fixed::ZERO {
            position.opened_seq = seq;
        }
        let before = position.size;
        let closing = (before.raw() > 0 && !buy) || (before.raw() < 0 && buy);
        // #56/R4: a reduce-only order can rest while another order closes the
        // position. When it later fills, the engine fill is real but the
        // ledger must not open the opposite side. Apply only the closing
        // quantity and drop the excess.
        let applied = if order.reduce_only {
            if closing {
                qty.min(before.abs())
            } else {
                Fixed::ZERO
            }
        } else {
            qty
        };
        if applied < qty {
            self.reduce_only_excess_fills = self.reduce_only_excess_fills.saturating_add(1);
        }
        if applied <= Fixed::ZERO {
            return Ok((Fixed::ZERO, Fixed::ZERO));
        }
        let delta = Fixed::from_raw(if buy { applied.raw() } else { -applied.raw() });
        let mut realized = Fixed::ZERO;
        if closing {
            let close_qty = before.abs().min(applied);
            realized = if before.raw() > 0 {
                (price - position.entry_price) * multiplier * close_qty
            } else {
                (position.entry_price - price) * multiplier * close_qty
            };
            position.realized_pnl += realized;
            let released = if close_qty >= before.abs() {
                position.margin
            } else {
                position.margin * close_qty / before.abs()
            };
            if released > Fixed::ZERO {
                position.margin -= released;
                self.adjust_user_held(order.user, asset, -released);
                self.adjust_user_available(order.user, asset, released);
            }
            let after = before + delta;
            if after.raw() == 0 {
                position.entry_price = Fixed::ZERO;
            } else if (after.raw() > 0) != (before.raw() > 0) {
                // Flipped: the residual opens at this fill price.
                let residual = after.abs();
                position.entry_price = price;
                let requested = if after.raw() < 0 {
                    order.im_per_contract * residual
                } else {
                    Fixed::ZERO
                };
                self.move_hold_to_margin(&order, requested, &mut position, asset);
            }
        } else {
            let abs_before = before.abs();
            let new_abs = abs_before + applied;
            position.entry_price = if new_abs > Fixed::ZERO {
                (position.entry_price * abs_before + price * applied) / new_abs
            } else {
                price
            };
            if delta.raw() < 0 {
                let requested = order.im_per_contract * applied;
                self.move_hold_to_margin(&order, requested, &mut position, asset);
            }
        }
        position.size = before + delta;
        position.state = if position.size == Fixed::ZERO {
            OptionPositionState::Closed
        } else {
            OptionPositionState::Open
        };
        if position.size.raw() < 0 {
            position.im_per_contract = position.im_per_contract.max(order.im_per_contract);
            position.mm_per_contract = position.mm_per_contract.max(order.mm_per_contract);
            position.margin_mode = order.margin_mode;
            position.requested_leverage = order.requested_leverage;
            position.risk_epoch = order.risk_epoch;
        }
        position.updated_seq = seq;
        if position.size == Fixed::ZERO {
            // A closed position is dead state. Removing it keeps a multi-year
            // daily chain bounded; reads already hide closed positions. Keep a
            // zero-size position only if margin dust remains, so the state
            // invariant still surfaces the accounting bug instead of dropping it.
            if position.margin == Fixed::ZERO {
                self.adjust_contract_open(order.contract, old_position.as_ref(), None);
                self.positions.remove(&key);
                self.user_positions.remove(&key);
                self.contract_positions.remove(&(key.1, key.0));
                return Ok((applied, realized));
            }
        }
        self.adjust_contract_open(order.contract, old_position.as_ref(), Some(&position));
        self.positions.insert(key, position);
        self.user_positions.insert(key);
        self.contract_positions.insert((key.1, key.0));
        Ok((applied, realized))
    }

    /// Moves up to `amount` from the order hold into the position's margin
    /// claim. The user's held total is unchanged.
    fn move_hold_to_margin(
        &mut self,
        order: &OrderIntent,
        amount: Fixed,
        position: &mut OptionPosition,
        asset: AssetId,
    ) {
        if amount <= Fixed::ZERO {
            return;
        }
        let from_hold = self.take_hold(order, amount);
        let mut taken = from_hold;
        let rest = amount - from_hold;
        if rest > Fixed::ZERO {
            // The dispatcher can settle a cancel from the engine response
            // before the ingestor applies an earlier fill, so the order's hold
            // may already be released. Collect the short margin from available
            // collateral instead of opening an uncollateralized short.
            let available = self.available(order.user, asset).max(Fixed::ZERO);
            let extra = rest.min(available);
            if extra > Fixed::ZERO {
                self.adjust_user_available(order.user, asset, -extra);
                self.adjust_user_held(order.user, asset, extra);
                taken += extra;
            }
        }
        if taken > Fixed::ZERO {
            position.margin += taken;
            // `take_hold` moved the hold portion out of `held`; keep it in
            // `held` as position margin. The available fallback was already
            // added to `held` above.
            self.adjust_user_held(order.user, asset, from_hold);
        }
    }

    fn take_hold(&mut self, order: &OrderIntent, amount: Fixed) -> Fixed {
        if amount <= Fixed::ZERO {
            return Fixed::ZERO;
        }
        let Some(hold) = self.holds.get_mut(&order.hold_id) else {
            return Fixed::ZERO;
        };
        let taken = hold.amount.min(amount).max(Fixed::ZERO);
        hold.amount -= taken;
        let user = hold.user;
        let asset = hold.asset;
        let empty = hold.amount == Fixed::ZERO;
        if empty {
            self.holds.remove(&order.hold_id);
        }
        if taken > Fixed::ZERO {
            self.adjust_user_held(user, asset, -taken);
        }
        taken
    }

    fn fill_order(&mut self, order_id: OrderId, qty: Fixed, seq: u64) {
        let Some(mut order) = self.orders.get(&order_id).copied() else {
            return;
        };
        let was_terminal = order.state.is_terminal();
        let qty = qty.min(order.open_volume());
        if qty <= Fixed::ZERO {
            return;
        }
        order.filled_volume += qty;
        order.updated_seq = seq;
        if order.reduce_only && !was_terminal {
            // A terminal order already released its whole reservation when the
            // dispatcher settled the cancel response.
            let key = (order.user, order.contract, order.side);
            if let Some(reserved) = self.reduce_reserved.get_mut(&key) {
                *reserved -= qty;
                if *reserved <= Fixed::ZERO {
                    self.reduce_reserved.remove(&key);
                }
            }
        }
        if order.open_volume() == Fixed::ZERO {
            // Persist the incremented copy before terminating: `terminate_order`
            // re-reads the order and would otherwise reset `filled_volume`.
            order.state = OrderState::Filled;
            self.orders.insert(order_id, order);
            self.terminate_order(order_id, OrderState::Filled, seq);
        } else if was_terminal {
            // A fill ordered before an early cancel settlement consumes volume
            // but must not reopen or resurrect a cancelled order.
            self.orders.insert(order_id, order);
        } else {
            order.state = OrderState::PartiallyFilled;
            self.orders.insert(order_id, order);
            self.sync_open_order_index(order_id);
        }
    }

    fn record_seen_fill(&mut self, key: FillKey) {
        if !self.seen_fills.insert(key) {
            return;
        }
        self.seen_fill_order.push_back(key);
        while self.seen_fill_order.len() > SEEN_FILL_LIMIT {
            if let Some(old) = self.seen_fill_order.pop_front() {
                self.seen_fills.remove(&old);
            }
        }
    }
}

fn event_id_le(left: EventId, right: EventId) -> bool {
    (left.log_index, left.ordinal) <= (right.log_index, right.ordinal)
}

impl OptionState {
    #[allow(clippy::too_many_arguments)]
    fn adjust_margin(
        &mut self,
        decision_id: DecisionId,
        user: UserId,
        contract: ContractId,
        position_seq: u64,
        target_initial_margin: Fixed,
        risk_epoch: u64,
        seq: u64,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        if target_initial_margin < Fixed::ZERO {
            return Err(OptionErrorCode::InvalidOrder);
        }
        if let Some(existing) = self.margin_decisions.get(&decision_id) {
            if existing.user != user
                || existing.contract != contract
                || existing.target_margin != target_initial_margin
                || existing.risk_epoch != risk_epoch
            {
                return Err(OptionErrorCode::DecisionConflict);
            }
            let margin = self
                .positions
                .get(&(user, contract))
                .map_or(Fixed::ZERO, |position| position.margin);
            return Ok(OptionOutcome::MarginAdjusted {
                decision_id,
                user,
                contract,
                margin,
            });
        }
        let spec = self
            .contracts
            .get(&contract)
            .ok_or(OptionErrorCode::UnknownContract)?
            .clone();
        let asset = spec.settlement_asset;
        let mut position = *self
            .positions
            .get(&(user, contract))
            .ok_or(OptionErrorCode::UnknownPosition)?;
        if position.size >= Fixed::ZERO {
            return Err(OptionErrorCode::UnknownPosition);
        }
        if position_seq != 0 && position_seq != position.updated_seq {
            return Err(OptionErrorCode::DecisionConflict);
        }
        let current = position.margin;
        if target_initial_margin > current {
            let delta = target_initial_margin - current;
            if self.available(user, asset) < delta {
                return Err(OptionErrorCode::MarginTopUpRequired);
            }
            self.adjust_user_available(user, asset, -delta);
            self.adjust_user_held(user, asset, delta);
        } else if target_initial_margin < current {
            let release = current - target_initial_margin;
            self.adjust_user_held(user, asset, -release);
            self.adjust_user_available(user, asset, release);
        }
        position.margin = target_initial_margin;
        position.im_per_contract = if position.abs_size() > Fixed::ZERO {
            target_initial_margin / position.abs_size()
        } else {
            Fixed::ZERO
        };
        position.risk_epoch = risk_epoch;
        position.updated_seq = seq;
        self.positions.insert((user, contract), position);
        self.contract_positions.insert((contract, user));
        self.margin_decisions.insert(
            decision_id,
            MarginAdjustment {
                decision_id,
                user,
                contract,
                target_margin: target_initial_margin,
                risk_epoch,
                seq,
            },
        );
        self.margin_by_contract
            .entry(contract)
            .or_default()
            .insert(decision_id);
        self.trim_decisions();
        Ok(OptionOutcome::MarginAdjusted {
            decision_id,
            user,
            contract,
            margin: target_initial_margin,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn liquidate_position(
        &mut self,
        decision_id: DecisionId,
        user: UserId,
        contract: ContractId,
        position_seq: u64,
        mark_epoch: u64,
        execution_price: Fixed,
        reason: &str,
        evidence: &str,
        now_ms: u64,
        seq: u64,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        if let Some(existing) = self.liquidation_decisions.get(&decision_id) {
            if existing.user != user
                || existing.contract != contract
                || existing.position_seq != position_seq
                || existing.mark_epoch != mark_epoch
                || existing.execution_price != execution_price
                || existing.reason != reason
                || existing.evidence != evidence
            {
                return Err(OptionErrorCode::DecisionConflict);
            }
            return Ok(OptionOutcome::Liquidated {
                decision_id,
                user,
                contract,
                contracts: existing.contracts,
                execution_price: existing.execution_price,
                bankruptcy_price: existing.bankruptcy_price,
                margin_released: existing.margin_released,
                insurance_draw: existing.insurance_draw,
                shortfall: existing.shortfall,
                penalty: existing.penalty,
            });
        }
        if decision_id == 0
            || execution_price <= Fixed::ZERO
            || reason.len() > MAX_REASON_TEXT
            || evidence.len() > MAX_REASON_TEXT
        {
            return Err(OptionErrorCode::InvalidOrder);
        }
        let spec = self
            .contracts
            .get(&contract)
            .ok_or(OptionErrorCode::UnknownContract)?
            .clone();
        if matches!(
            spec.status,
            ContractStatus::Settling | ContractStatus::Settled | ContractStatus::Delisted
        ) {
            // Settlement owns every position from the first page; a forced
            // close would compete with the intrinsic settlement.
            return Err(OptionErrorCode::ContractNotTrading);
        }
        let policy = self
            .risk_policies
            .get(&spec.underlying_id)
            .ok_or(OptionErrorCode::InvalidRiskPolicy)?;
        let penalty_rate = policy.liquidation_penalty;
        let checkpoint = self
            .risk_checkpoints
            .get(&spec.underlying_id)
            .ok_or(OptionErrorCode::RiskCheckpointMissing)?;
        if checkpoint.epoch != mark_epoch {
            return Err(OptionErrorCode::StaleRisk);
        }
        if now_ms.saturating_sub(checkpoint.ts_ms) > policy.max_risk_age_ms
            || checkpoint.ts_ms > now_ms.saturating_add(policy.max_risk_age_ms)
        {
            return Err(OptionErrorCode::StaleRisk);
        }
        let mark = checkpoint
            .mark(contract)
            .ok_or(OptionErrorCode::InvalidRiskCheckpoint)?
            .mark;
        if mark <= Fixed::ZERO {
            return Err(OptionErrorCode::InvalidRiskCheckpoint);
        }
        let position = self
            .positions
            .get(&(user, contract))
            .copied()
            .ok_or(OptionErrorCode::UnknownPosition)?;
        if !position.is_open() || !position.is_short() {
            return Err(OptionErrorCode::UnknownPosition);
        }
        if position_seq != 0 && position.updated_seq != position_seq {
            return Err(OptionErrorCode::DecisionConflict);
        }
        if self.has_open_orders_for(user, contract) {
            return Err(OptionErrorCode::OpenOrdersRemain);
        }
        let account = self
            .account_risk(user, contract)
            .ok_or(OptionErrorCode::UnknownPosition)?;
        if policy.liquidation_health <= Fixed::ZERO || account.health > policy.liquidation_health {
            return Err(OptionErrorCode::AccountHealthy);
        }
        let deviation_bps =
            (execution_price - mark).abs().raw().saturating_mul(10_000) / mark.raw().max(1);
        if deviation_bps > i128::from(spec.price_band_bps) {
            return Err(OptionErrorCode::InvalidOrder);
        }

        let contracts = position.abs_size();
        let denominator = spec.contract_multiplier * contracts;
        if denominator <= Fixed::ZERO {
            return Err(OptionErrorCode::UnknownPosition);
        }
        let base_equity = account.cash + position.margin;
        let bankruptcy_price = position.entry_price + base_equity / denominator;
        let cost = execution_price * denominator;
        let fee_rate = spec.taker_fee_rate.max(Fixed::ZERO);
        let fee = cost * fee_rate;
        let margin_released = position.margin;
        let asset = spec.settlement_asset;

        if margin_released > Fixed::ZERO {
            self.adjust_user_held(user, asset, -margin_released);
            self.adjust_user_available(user, asset, margin_released);
        }
        let available = self.available(user, asset).max(Fixed::ZERO);
        let pay = available.min(cost).max(Fixed::ZERO);
        self.adjust_user_available(user, asset, -pay);
        self.clearing(asset).available += pay;
        let available = self.available(user, asset).max(Fixed::ZERO);
        let pay_fee = available.min(fee).max(Fixed::ZERO);
        self.adjust_user_available(user, asset, -pay_fee);
        self.fee(asset).available += pay_fee;

        // The penalty is a fraction of the closed notional and funds the
        // insurance pool. It is charged from collateral left after the close
        // cost and fee; an insolvent account pays what it has, and the cost/fee
        // shortfall below still draws the pool. Charging the penalty after the
        // cost avoids the pool paying itself.
        let penalty_assessed = cost * penalty_rate;
        let available = self.available(user, asset).max(Fixed::ZERO);
        let penalty = available.min(penalty_assessed).max(Fixed::ZERO);
        if penalty > Fixed::ZERO {
            self.adjust_user_available(user, asset, -penalty);
            self.insurance_account(spec.insurance_pool, asset).available += penalty;
            let fund = self
                .insurance
                .entry(spec.insurance_pool)
                .or_insert(InsuranceFund {
                    pool: spec.insurance_pool,
                    balance: Fixed::ZERO,
                });
            fund.balance += penalty;
        }

        // An unpaid penalty remains part of the close deficit; the insurance
        // draw/shortfall waterfall below absorbs it.
        let penalty_unpaid = penalty_assessed - penalty;
        let mut uncovered = (cost - pay) + (fee - pay_fee) + penalty_unpaid;
        let mut insurance_draw = Fixed::ZERO;
        if uncovered > Fixed::ZERO {
            let balance = self
                .insurance
                .get(&spec.insurance_pool)
                .map_or(Fixed::ZERO, |fund| fund.balance);
            insurance_draw = balance.min(uncovered).max(Fixed::ZERO);
            if insurance_draw > Fixed::ZERO {
                if let Some(fund) = self.insurance.get_mut(&spec.insurance_pool) {
                    fund.balance -= insurance_draw;
                }
                self.insurance_account(spec.insurance_pool, asset).available -= insurance_draw;
                self.clearing(asset).available += insurance_draw;
                uncovered -= insurance_draw;
            }
        }
        let shortfall = uncovered;
        let old_position = self.positions.get(&(user, contract)).copied();
        self.adjust_contract_open(contract, old_position.as_ref(), None);
        self.positions.remove(&(user, contract));
        self.user_positions.remove(&(user, contract));
        self.contract_positions.remove(&(contract, user));
        self.liquidation_decisions.insert(
            decision_id,
            OptionLiquidation {
                decision_id,
                user,
                contract,
                position_seq,
                mark_epoch,
                mark,
                execution_price,
                bankruptcy_price,
                contracts,
                margin_released,
                cost,
                fee,
                insurance_draw,
                shortfall,
                reason: reason.to_string(),
                evidence: evidence.to_string(),
                created_seq: seq,
                penalty,
            },
        );
        self.liquidation_by_contract
            .entry(contract)
            .or_default()
            .insert(decision_id);
        self.liquidation_by_user
            .entry(user)
            .or_default()
            .insert((seq, decision_id));
        self.trim_decisions();
        Ok(OptionOutcome::Liquidated {
            decision_id,
            user,
            contract,
            contracts,
            execution_price,
            bankruptcy_price,
            margin_released,
            insurance_draw,
            shortfall,
            penalty,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn settle_expiry(
        &mut self,
        contract: ContractId,
        epoch: u64,
        settlement_price: Fixed,
        settlement_ts: u64,
        evidence: &str,
        max_positions: u32,
        seq: u64,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        if settlement_price <= Fixed::ZERO || evidence.len() > MAX_REASON_TEXT {
            return Err(OptionErrorCode::InvalidSettlementPrice);
        }
        let mut spec = self
            .contracts
            .get(&contract)
            .ok_or(OptionErrorCode::UnknownContract)?
            .clone();
        if settlement_ts < spec.expiry_ts {
            return Err(OptionErrorCode::ContractNotExpired);
        }
        if self.has_open_orders(contract) {
            return Err(OptionErrorCode::OpenOrdersRemain);
        }
        if let Some(existing) = self.settlements.get(&contract) {
            if existing.epoch != epoch {
                return Err(OptionErrorCode::ExpiryAlreadySettled);
            }
            if existing.settlement_price != settlement_price {
                return Err(OptionErrorCode::InvalidSettlementPrice);
            }
        } else {
            self.settlements.insert(
                contract,
                ExpirySettlement {
                    contract,
                    epoch,
                    settlement_price,
                    settlement_ts,
                    evidence: evidence.to_string(),
                    created_seq: seq,
                },
            );
            spec.status = ContractStatus::Settling;
            self.contracts.insert(contract, spec.clone());
        }

        let start = match self.settlement_cursor.get(&contract).copied() {
            Some(cursor) => std::ops::Bound::Excluded((contract, cursor)),
            None => std::ops::Bound::Included((contract, 0)),
        };
        let max_positions = if max_positions == 0 {
            usize::MAX
        } else {
            max_positions as usize
        };
        let users: Vec<UserId> = self
            .contract_positions
            .range((start, std::ops::Bound::Included((contract, UserId::MAX))))
            .filter(|(_, user)| {
                self.positions
                    .get(&(*user, contract))
                    .is_some_and(|position| position.is_open())
            })
            .map(|(_, user)| *user)
            .take(max_positions)
            .collect();
        let mut exercises = 0u32;
        for user in &users {
            if let Some(position) = self.positions.get(&(*user, contract)).copied()
                && position.is_open()
            {
                if self.settlement_records.contains_key(&(contract, *user)) {
                    continue;
                }
                self.settle_position(&spec, &position, settlement_price, epoch, seq);
                self.settlement_cursor.insert(contract, *user);
                self.push_user_event(
                    *user,
                    contract,
                    None,
                    OptionUserEventKind::RiskChanged,
                    None,
                );
                exercises += 1;
            }
        }
        let remaining = self
            .contract_positions
            .range((
                std::ops::Bound::Included((contract, 0)),
                std::ops::Bound::Included((contract, UserId::MAX)),
            ))
            .any(|(_, user)| {
                self.positions
                    .get(&(*user, contract))
                    .is_some_and(|position| position.is_open())
            });
        if !remaining {
            if spec.status != ContractStatus::Delisted {
                spec.status = ContractStatus::Settled;
            }
            self.contracts.insert(contract, spec);
            self.settlement_cursor.remove(&contract);
        }
        Ok(OptionOutcome::ExpirySettled {
            contract,
            epoch,
            settlement_price,
            exercises,
            done: !remaining,
        })
    }

    fn settle_position(
        &mut self,
        spec: &OptionContractSpec,
        position: &OptionPosition,
        settlement_price: Fixed,
        _epoch: u64,
        seq: u64,
    ) {
        let asset = spec.settlement_asset;
        let multiplier = spec.contract_multiplier;
        let contracts = position.abs_size();
        let intrinsic = spec.intrinsic(settlement_price);
        let value = intrinsic * multiplier * contracts;
        let fee = value * spec.settlement_fee_rate;
        let mut shortfall = Fixed::ZERO;
        if position.size.raw() > 0 {
            // Long: the clearing boundary pays the intrinsic value.
            self.clearing(asset).available -= value;
            self.adjust_user_available(position.user, asset, value - fee);
            self.fee(asset).available += fee;
        } else if position.size.raw() < 0 {
            // Short: the position's margin is released first, then available
            // collateral pays. An uncovered balance draws the insurance pool;
            // the remainder is a recorded platform shortfall and is never
            // charged as a negative user balance.
            if position.margin > Fixed::ZERO {
                self.adjust_user_held(position.user, asset, -position.margin);
                self.adjust_user_available(position.user, asset, position.margin);
            }
            let mut available = self.available(position.user, asset).max(Fixed::ZERO);
            let pay_value = available.min(value).max(Fixed::ZERO);
            available -= pay_value;
            self.adjust_user_available(position.user, asset, -pay_value);
            self.clearing(asset).available += pay_value;
            let pay_fee = available.min(fee).max(Fixed::ZERO);
            self.adjust_user_available(position.user, asset, -pay_fee);
            self.fee(asset).available += pay_fee;
            let mut uncovered = (value - pay_value) + (fee - pay_fee);
            if uncovered > Fixed::ZERO {
                let balance = self
                    .insurance
                    .get(&spec.insurance_pool)
                    .map_or(Fixed::ZERO, |fund| fund.balance);
                let draw = balance.min(uncovered).max(Fixed::ZERO);
                if draw > Fixed::ZERO {
                    if let Some(fund) = self.insurance.get_mut(&spec.insurance_pool) {
                        fund.balance -= draw;
                    }
                    self.insurance_account(spec.insurance_pool, asset).available -= draw;
                    self.clearing(asset).available += draw;
                    uncovered -= draw;
                }
                shortfall = uncovered;
            }
        }
        let old_position = self
            .positions
            .get(&(position.user, spec.contract_id))
            .copied();
        self.adjust_contract_open(spec.contract_id, old_position.as_ref(), None);
        self.positions.remove(&(position.user, spec.contract_id));
        self.user_positions
            .remove(&(position.user, spec.contract_id));
        self.contract_positions
            .remove(&(spec.contract_id, position.user));
        self.settlements_by_user
            .entry(position.user)
            .or_default()
            .insert(spec.contract_id);
        self.settlement_records.insert(
            (spec.contract_id, position.user),
            OptionSettlement {
                contract: spec.contract_id,
                user: position.user,
                contracts,
                settlement_price,
                intrinsic,
                value,
                fee,
                shortfall,
                long: position.size.raw() > 0,
                seq,
            },
        );
        self.trim_settlement_records();
    }

    fn has_open_orders(&self, contract: ContractId) -> bool {
        self.contract_open_orders
            .get(&contract)
            .is_some_and(|ids| !ids.is_empty())
    }

    fn has_open_orders_for(&self, user: UserId, contract: ContractId) -> bool {
        self.user_open_orders.get(&user).is_some_and(|ids| {
            ids.iter().any(|(_, order_id)| {
                self.orders
                    .get(order_id)
                    .is_some_and(|order| order.contract == contract)
            })
        })
    }

    /// Administrative chain close. Unlike normal expiry this may run before
    /// `expiry_ts`; it atomically expires every working order (releasing its
    /// hold), settles every open position at the supplied price or the fresh
    /// replicated underlying price, releases short margin and marks the
    /// contract `Delisted`. It is idempotent once terminal.
    fn admin_close_contract(
        &mut self,
        contract: ContractId,
        requested_price: Fixed,
        now_ms: u64,
        reason: &str,
        seq: u64,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        if now_ms == 0 || reason.len() > MAX_REASON_TEXT {
            return Err(OptionErrorCode::InvalidOrder);
        }
        let mut spec = self
            .contracts
            .get(&contract)
            .ok_or(OptionErrorCode::UnknownContract)?
            .clone();
        let existing = self.settlements.get(&contract).cloned();
        let open_positions = self
            .contract_positions
            .range((contract, 0)..=(contract, UserId::MAX))
            .any(|(_, user)| {
                self.positions
                    .get(&(*user, contract))
                    .is_some_and(OptionPosition::is_open)
            });
        if spec.status == ContractStatus::Delisted
            && !self.has_open_orders(contract)
            && !open_positions
        {
            let (price, ts) = existing
                .as_ref()
                .map_or((requested_price, now_ms), |settlement| {
                    (settlement.settlement_price, settlement.settlement_ts)
                });
            if price <= Fixed::ZERO {
                return Err(OptionErrorCode::InvalidSettlementPrice);
            }
            return Ok(OptionOutcome::AdminClosed {
                contract,
                orders_expired: 0,
                positions_settled: 0,
                settlement_price: price,
                settlement_ts: ts,
                status: ContractStatus::Delisted,
                already_closed: true,
            });
        }
        let settlement_price = if let Some(existing) = &existing {
            existing.settlement_price
        } else if requested_price > Fixed::ZERO {
            requested_price
        } else {
            let checkpoint = self
                .risk_checkpoints
                .get(&spec.underlying_id)
                .ok_or(OptionErrorCode::RiskCheckpointMissing)?;
            if let Some(policy) = self.risk_policies.get(&spec.underlying_id)
                && (now_ms.saturating_sub(checkpoint.ts_ms) > policy.max_risk_age_ms
                    || checkpoint.ts_ms > now_ms.saturating_add(policy.max_risk_age_ms))
            {
                return Err(OptionErrorCode::StaleRisk);
            }
            if checkpoint.underlying_price <= Fixed::ZERO {
                return Err(OptionErrorCode::InvalidRiskCheckpoint);
            }
            checkpoint.underlying_price
        };
        if settlement_price <= Fixed::ZERO {
            return Err(OptionErrorCode::InvalidSettlementPrice);
        }

        // Cancel every non-terminal order first. `terminate_order` releases
        // the premium/margin hold, clears pending cancels/amends, retires the
        // outbox rows and records the terminal order.
        let open_order_ids: Vec<OrderId> = self
            .contract_open_orders
            .get(&contract)
            .map(|ids| ids.iter().map(|(_, order_id)| *order_id).collect())
            .unwrap_or_default();
        let mut orders_expired = 0u32;
        for order_id in open_order_ids {
            let Some(order) = self.orders.get(&order_id).copied() else {
                continue;
            };
            if order.state.is_terminal() {
                continue;
            }
            self.terminate_order(order_id, OrderState::Expired, seq);
            self.push_user_event(
                order.user,
                contract,
                Some(order_id),
                OptionUserEventKind::OrderChanged,
                None,
            );
            orders_expired += 1;
        }

        let (epoch, settlement_ts) = if let Some(existing) = existing {
            (existing.epoch, existing.settlement_ts)
        } else {
            let settlement_ts = now_ms;
            self.settlements.insert(
                contract,
                ExpirySettlement {
                    contract,
                    epoch: 1,
                    settlement_price,
                    settlement_ts,
                    evidence: reason.to_string(),
                    created_seq: seq,
                },
            );
            spec.status = ContractStatus::Settling;
            self.contracts.insert(contract, spec.clone());
            (1, settlement_ts)
        };

        let users: Vec<UserId> = self
            .contract_positions
            .range((contract, 0)..=(contract, UserId::MAX))
            .map(|(_, user)| *user)
            .collect();
        let mut positions_settled = 0u32;
        for user in users {
            let Some(position) = self.positions.get(&(user, contract)).copied() else {
                continue;
            };
            if !position.is_open() {
                continue;
            }
            if self.settlement_records.contains_key(&(contract, user)) {
                // A live position paired with a frozen settlement row is an
                // invariant violation; refuse rather than double settle it.
                return Err(OptionErrorCode::InvalidOrder);
            }
            self.settle_position(&spec, &position, settlement_price, epoch, seq);
            self.push_user_event(user, contract, None, OptionUserEventKind::RiskChanged, None);
            positions_settled += 1;
        }
        self.settlement_cursor.remove(&contract);
        let still_open = self.has_open_orders(contract)
            || self
                .contract_positions
                .range((contract, 0)..=(contract, UserId::MAX))
                .any(|(_, user)| {
                    self.positions
                        .get(&(*user, contract))
                        .is_some_and(OptionPosition::is_open)
                });
        if still_open {
            return Err(OptionErrorCode::InvalidOrder);
        }
        self.target_status.remove(&spec.target);
        self.reduce_reserved.retain(|(_, id, _), _| *id != contract);
        spec.status = ContractStatus::Delisted;
        self.contracts.insert(contract, spec);
        self.trim_contracts();
        Ok(OptionOutcome::AdminClosed {
            contract,
            orders_expired,
            positions_settled,
            settlement_price,
            settlement_ts,
            status: ContractStatus::Delisted,
            already_closed: false,
        })
    }

    fn set_contract_status(
        &mut self,
        contract: ContractId,
        status: ContractStatus,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        let (current, target) = {
            let spec = self
                .contracts
                .get(&contract)
                .ok_or(OptionErrorCode::UnknownContract)?;
            (spec.status, spec.target)
        };
        if status == ContractStatus::Delisted && current != ContractStatus::Delisted {
            // Delisting is the tombstone after settlement. It must not hide an
            // unsettled contract, and it must not strand open positions or
            // live orders.
            if current != ContractStatus::Settled
                || !self.settlements.contains_key(&contract)
                || self.has_open_orders(contract)
                || self
                    .positions
                    .values()
                    .any(|position| position.contract == contract && position.is_open())
            {
                return Err(OptionErrorCode::InvalidOrder);
            }
        }
        if current == ContractStatus::Delisted && status != ContractStatus::Delisted {
            return Err(OptionErrorCode::InvalidOrder);
        }
        if current == ContractStatus::Settled
            && status != ContractStatus::Settled
            && status != ContractStatus::Delisted
        {
            // Settlement is an immutable boundary; only the tombstone may
            // follow it.
            return Err(OptionErrorCode::InvalidOrder);
        }
        if status == ContractStatus::Settled
            && current != ContractStatus::Settled
            && (!self.settlements.contains_key(&contract)
                || self.has_open_orders(contract)
                || self
                    .positions
                    .values()
                    .any(|position| position.contract == contract && position.is_open()))
        {
            // No false `Settled`: settlement state is written by
            // `SettleExpiryBatch`, which also records the immutable price, and
            // it may only follow a fully exercised contract.
            return Err(OptionErrorCode::InvalidOrder);
        }
        if status == ContractStatus::Delisted {
            // A retired contract has no live target gate or reservation. Keep
            // `engine_cursors` until the terminal contract prunes: the ingestor
            // may still be draining its last page.
            self.target_status.remove(&target);
            self.settlement_cursor.remove(&contract);
            self.reduce_reserved.retain(|(_, id, _), _| *id != contract);
        }
        let spec = self
            .contracts
            .get_mut(&contract)
            .ok_or(OptionErrorCode::UnknownContract)?;
        spec.status = status;
        if matches!(status, ContractStatus::Settled | ContractStatus::Delisted) {
            self.trim_contracts();
        }
        Ok(OptionOutcome::ContractStatus { contract, status })
    }

    fn fund_insurance(
        &mut self,
        transfer_id: TransferId,
        pool: u32,
        asset: AssetId,
        amount: Fixed,
        _seq: u64,
    ) -> Result<OptionOutcome, OptionErrorCode> {
        if pool == 0
            || asset == 0
            || amount <= Fixed::ZERO
            || transfer_id >= INSURANCE_REF_NAMESPACE
        {
            return Err(OptionErrorCode::InvalidOrder);
        }
        let key = INSURANCE_REF_NAMESPACE | transfer_id;
        if let Some(existing) = self.transfers.get(&key) {
            if existing.asset != asset || existing.amount != amount {
                return Err(OptionErrorCode::TransferConflict);
            }
            let balance = self
                .insurance
                .get(&pool)
                .map_or(Fixed::ZERO, |fund| fund.balance);
            return Ok(OptionOutcome::InsuranceFunded { pool, balance });
        }
        self.external(asset).available -= amount;
        self.insurance_account(pool, asset).available += amount;
        let fund = self.insurance.entry(pool).or_insert(InsuranceFund {
            pool,
            balance: Fixed::ZERO,
        });
        fund.balance += amount;
        let balance = fund.balance;
        self.transfers.insert(
            key,
            TransferRecord {
                user: 0,
                asset,
                amount,
                credit: true,
            },
        );
        self.trim_transfers();
        Ok(OptionOutcome::InsuranceFunded { pool, balance })
    }

    fn record_terminal_order(&mut self, order_id: OrderId) {
        self.record_terminal_order_to(order_id, TERMINAL_ORDER_LIMIT);
    }

    fn record_terminal_order_to(&mut self, order_id: OrderId, limit: usize) {
        if !self.terminal_order_set.insert(order_id) {
            return;
        }
        self.terminal_orders.push_back(order_id);
        while self.terminal_orders.len() > limit {
            if let Some(old) = self.terminal_orders.pop_front() {
                self.terminal_order_set.remove(&old);
                if let Some(order) = self.orders.get(&old).cloned() {
                    self.pruned_archive.push(ArchiveRecord::Order {
                        order: Box::new(order),
                    });
                }
                self.remove_order(old);
            }
        }
    }

    fn remove_order(&mut self, order_id: OrderId) {
        let Some(order) = self.orders.remove(&order_id) else {
            return;
        };
        self.remove_order_indexes(&order);
        self.orders_recent.remove(&(order.created_seq, order_id));
        self.client_keys.remove(&(order.user, order.client_key));
        self.client_order_ids.remove(&order_id);
        let empty = self.user_orders.get_mut(&order.user).is_some_and(|ids| {
            ids.remove(&(order.created_seq, order_id));
            ids.is_empty()
        });
        if empty {
            self.user_orders.remove(&order.user);
        }
        for kind in [OutboxKind::Submit, OutboxKind::Cancel, OutboxKind::Amend] {
            if let Some(record) = self.outbox.remove(&(order_id, kind)) {
                self.outbox_pending.remove(&(record.seq, order_id, kind));
                if let Some(target) = self.contracts.get(&order.contract).map(|spec| spec.target)
                    && let Some(index) = self.outbox_index.get_mut(&target)
                {
                    index.remove(&(record.seq, order_id, kind));
                }
            }
            self.outbox_leases.remove(&(order_id, kind));
        }
        if let Some(sequence) = order.engine_sequence
            && let Some(target) = self.contracts.get(&order.contract).map(|spec| spec.target)
        {
            self.sequence_orders.remove(&(target, sequence));
        }
    }

    fn record_terminal_bridge_transfer(&mut self, transfer_id: TransferId) {
        self.bridge_terminal.push_back(transfer_id);
        while self.bridge_terminal.len() > TERMINAL_BRIDGE_LIMIT {
            if let Some(old) = self.bridge_terminal.pop_front()
                && let Some(transfer) = self.bridge_transfers.remove(&old)
            {
                match transfer.state {
                    BridgeState::Complete => {
                        self.bridge_complete_count = self.bridge_complete_count.saturating_sub(1);
                    }
                    BridgeState::Failed => {
                        self.bridge_failed_count = self.bridge_failed_count.saturating_sub(1);
                    }
                    _ => {}
                }
                self.bridge_by_user
                    .get_mut(&transfer.user)
                    .map(|ids| ids.remove(&(transfer.created_ms, old)));
            }
        }
    }
}

impl OptionState {
    pub fn canonical(&self) -> CanonicalState {
        let mut accounts: Vec<_> = self
            .accounts
            .iter()
            .map(|(key, buckets)| (*key, *buckets))
            .collect();
        accounts.sort_by_key(|(key, _)| *key);
        let mut holds: Vec<_> = self.holds.iter().map(|(id, hold)| (*id, *hold)).collect();
        holds.sort_by_key(|(id, _)| *id);
        let mut contracts: Vec<_> = self.contracts.values().cloned().collect();
        contracts.sort_by_key(|spec| spec.contract_id);
        let mut risk_policies: Vec<_> = self.risk_policies.values().cloned().collect();
        risk_policies.sort_by_key(|policy| policy.underlying_id);
        let mut risk_checkpoints: Vec<_> = self.risk_checkpoints.values().cloned().collect();
        for checkpoint in &mut risk_checkpoints {
            checkpoint.marks.sort_by_key(|mark| mark.contract);
        }
        risk_checkpoints.sort_by_key(|checkpoint| checkpoint.underlying_id);
        let mut positions: Vec<_> = self.positions.values().copied().collect();
        positions.sort_by_key(|position| (position.user, position.contract));
        let mut orders: Vec<_> = self.orders.values().cloned().collect();
        orders.sort_by_key(|order| order.id);
        let mut outbox: Vec<_> = self.outbox.values().copied().collect();
        outbox.sort_by_key(|record| (record.seq, record.order_id, record.kind));
        let mut outbox_leases: Vec<_> = self
            .outbox_leases
            .iter()
            .map(|((order_id, kind), lease)| (*order_id, *kind, *lease))
            .collect();
        outbox_leases.sort_by_key(|(order_id, kind, _)| (*order_id, *kind));
        let mut target_status: Vec<_> = self.target_status.values().cloned().collect();
        target_status.sort_by_key(|status| status.target);
        let mut engine_cursors: Vec<_> = self
            .engine_cursors
            .iter()
            .map(|((target, engine), cursor)| (*target, *engine, *cursor))
            .collect();
        engine_cursors.sort_by_key(|(target, engine, _)| (*target, *engine));
        let mut insurance: Vec<_> = self.insurance.values().copied().collect();
        insurance.sort_by_key(|fund| fund.pool);
        let mut settlements: Vec<_> = self.settlements.values().cloned().collect();
        settlements.sort_by_key(|settlement| settlement.contract);
        let mut settlement_records: Vec<_> = self.settlement_records.values().copied().collect();
        settlement_records.sort_by_key(|record| (record.contract, record.user));
        let mut margin_decisions: Vec<_> = self.margin_decisions.values().copied().collect();
        margin_decisions.sort_by_key(|decision| decision.decision_id);
        let mut liquidation_decisions: Vec<_> =
            self.liquidation_decisions.values().cloned().collect();
        liquidation_decisions.sort_by_key(|decision| decision.decision_id);
        let mut bridge_transfers: Vec<_> = self.bridge_transfers.values().cloned().collect();
        bridge_transfers.sort_by_key(|transfer| (transfer.created_ms, transfer.transfer_id));
        let mut bridge_backing: Vec<_> = self.bridge_backing.values().cloned().collect();
        bridge_backing.sort_by_key(|backing| backing.asset);
        let mut transfers: Vec<_> = self
            .transfers
            .iter()
            .map(|(id, record)| (*id, *record))
            .collect();
        transfers.sort_by_key(|(id, _)| *id);
        let mut client_order_ids: Vec<_> = self
            .client_order_ids
            .iter()
            .map(|(order_id, client_order_id)| (*order_id, client_order_id.clone()))
            .collect();
        client_order_ids.sort_by_key(|(order_id, _)| *order_id);
        let fill_records: Vec<OptionFillRecord> = self.fill_records.values().cloned().collect();
        CanonicalState {
            accounts,
            holds,
            contracts,
            risk_policies,
            risk_checkpoints,
            positions,
            orders,
            outbox,
            outbox_leases,
            target_status,
            engine_cursors,
            seen_fills: self.seen_fill_order.iter().copied().collect(),
            insurance,
            settlements,
            settlement_records,
            margin_decisions,
            liquidation_decisions,
            bridge_transfers,
            bridge_backing,
            transfers,
            terminal_orders: self.terminal_orders.iter().copied().collect(),
            bridge_terminal: self.bridge_terminal.iter().copied().collect(),
            seq: self.seq,
            client_order_ids,
            fill_records,
        }
    }

    pub fn from_canonical(state: CanonicalState) -> Self {
        let mut next = Self::from_canonical_unindexed(state);
        next.rebuild_derived();
        next
    }

    /// Snapshot loader entry point. Derived indexes are left empty; the loader
    /// must call [`OptionState::trim_terminal_on_load`], which rebuilds them
    /// once after retention pruning.
    pub(crate) fn from_canonical_unindexed(state: CanonicalState) -> Self {
        Self {
            accounts: state.accounts.into_iter().collect(),
            holds: state.holds.into_iter().collect(),
            contracts: state
                .contracts
                .into_iter()
                .map(|spec| (spec.contract_id, spec))
                .collect(),
            risk_policies: state
                .risk_policies
                .into_iter()
                .map(|policy| (policy.underlying_id, policy))
                .collect(),
            risk_checkpoints: state
                .risk_checkpoints
                .into_iter()
                .map(|checkpoint| (checkpoint.underlying_id, checkpoint))
                .collect(),
            positions: state
                .positions
                .into_iter()
                .map(|position| ((position.user, position.contract), position))
                .collect(),
            orders: state
                .orders
                .into_iter()
                .map(|order| (order.id, order))
                .collect(),
            outbox: state
                .outbox
                .into_iter()
                .map(|record| ((record.order_id, record.kind), record))
                .collect(),
            outbox_leases: state
                .outbox_leases
                .into_iter()
                .map(|(order_id, kind, lease)| ((order_id, kind), lease))
                .collect(),
            target_status: state
                .target_status
                .into_iter()
                .map(|status| (status.target, status))
                .collect(),
            engine_cursors: state
                .engine_cursors
                .into_iter()
                .map(|(target, engine, cursor)| ((target, engine), cursor))
                .collect(),
            seen_fill_order: state.seen_fills.into_iter().collect(),
            insurance: state
                .insurance
                .into_iter()
                .map(|fund| (fund.pool, fund))
                .collect(),
            settlements: state
                .settlements
                .into_iter()
                .map(|settlement| (settlement.contract, settlement))
                .collect(),
            settlement_records: state
                .settlement_records
                .into_iter()
                .map(|record| ((record.contract, record.user), record))
                .collect(),
            margin_decisions: state
                .margin_decisions
                .into_iter()
                .map(|decision| (decision.decision_id, decision))
                .collect(),
            liquidation_decisions: state
                .liquidation_decisions
                .into_iter()
                .map(|decision| (decision.decision_id, decision))
                .collect(),
            bridge_transfers: state
                .bridge_transfers
                .into_iter()
                .map(|transfer| (transfer.transfer_id, transfer))
                .collect(),
            bridge_backing: state
                .bridge_backing
                .into_iter()
                .map(|backing| (backing.asset, backing))
                .collect(),
            transfers: state.transfers.into_iter().collect(),
            terminal_orders: state.terminal_orders.into_iter().collect(),
            bridge_terminal: state.bridge_terminal.into_iter().collect(),
            seq: state.seq,
            client_order_ids: state.client_order_ids.into_iter().collect(),
            fill_records: state
                .fill_records
                .into_iter()
                .map(|record| ((record.log_index, record.ordinal, record.order_id), record))
                .collect(),
            ..Self::default()
        }
    }

    pub fn rebuild_derived(&mut self) {
        self.user_contract_fills.clear();
        for record in self.fill_records.values() {
            self.user_contract_fills
                .entry((record.user, record.contract))
                .or_default()
                .insert((record.log_index, record.ordinal, record.order_id));
        }
        self.user_positions = self.positions.keys().copied().collect();
        self.contract_positions = self
            .positions
            .keys()
            .map(|(user, contract)| (*contract, *user))
            .collect();
        self.contract_open.clear();
        for position in self
            .positions
            .values()
            .filter(|position| position.is_open())
        {
            let entry = self
                .contract_open
                .entry(position.contract)
                .or_insert((Fixed::ZERO, 0));
            entry.0 += position.abs_size();
            entry.1 += 1;
        }
        self.sequence_orders.clear();
        self.reduce_reserved.clear();
        self.user_orders.clear();
        self.contract_orders.clear();
        self.contract_open_orders.clear();
        self.user_open_orders.clear();
        self.orders_recent.clear();
        self.margin_by_contract.clear();
        for decision in self.margin_decisions.values() {
            self.margin_by_contract
                .entry(decision.contract)
                .or_default()
                .insert(decision.decision_id);
        }
        self.liquidation_by_contract.clear();
        self.liquidation_by_user.clear();
        for decision in self.liquidation_decisions.values() {
            self.liquidation_by_contract
                .entry(decision.contract)
                .or_default()
                .insert(decision.decision_id);
            self.liquidation_by_user
                .entry(decision.user)
                .or_default()
                .insert((decision.created_seq, decision.decision_id));
        }
        for order in self.orders.values() {
            let key = (order.created_seq, order.id);
            self.user_orders.entry(order.user).or_default().insert(key);
            self.contract_orders
                .entry(order.contract)
                .or_default()
                .insert(key);
            self.orders_recent.insert(key);
            if let Some(sequence) = order.engine_sequence
                && let Some(spec) = self.contracts.get(&order.contract)
            {
                self.sequence_orders
                    .insert((spec.target, sequence), order.id);
            }
            if !order.state.is_terminal() {
                self.contract_open_orders
                    .entry(order.contract)
                    .or_default()
                    .insert(key);
                self.user_open_orders
                    .entry(order.user)
                    .or_default()
                    .insert(key);
                if order.reduce_only {
                    *self
                        .reduce_reserved
                        .entry((order.user, order.contract, order.side))
                        .or_insert(Fixed::ZERO) += order.open_volume();
                }
            }
        }
        self.outbox_index.clear();
        self.outbox_pending.clear();
        for record in self.outbox.values() {
            if record.state == OutboxState::Pending {
                self.outbox_pending
                    .insert((record.seq, record.order_id, record.kind));
                if let Some(target) = self.outbox_target(record.order_id) {
                    self.outbox_index.entry(target).or_default().insert((
                        record.seq,
                        record.order_id,
                        record.kind,
                    ));
                }
            }
        }
        self.settlements_by_user.clear();
        for (contract, user) in self.settlement_records.keys() {
            self.settlements_by_user
                .entry(*user)
                .or_default()
                .insert(*contract);
        }
        self.bridge_by_user.clear();
        self.bridge_pending.clear();
        self.bridge_complete_count = 0;
        self.bridge_failed_count = 0;
        self.asset_liability.clear();
        for (key, buckets) in &self.accounts {
            if let AccountKey::User(_, asset) = key {
                *self.asset_liability.entry(*asset).or_insert(Fixed::ZERO) +=
                    buckets.available + buckets.held;
            }
        }
        self.asset_liability
            .retain(|_, value| *value != Fixed::ZERO);
        for transfer in self.bridge_transfers.values() {
            self.bridge_by_user
                .entry(transfer.user)
                .or_default()
                .insert((transfer.created_ms, transfer.transfer_id));
            if transfer.is_pending() {
                self.bridge_pending
                    .insert((transfer.created_ms, transfer.transfer_id));
            } else {
                match transfer.state {
                    BridgeState::Complete => self.bridge_complete_count += 1,
                    BridgeState::Failed => self.bridge_failed_count += 1,
                    _ => {}
                }
            }
        }
        self.seen_fills = self.seen_fill_order.iter().copied().collect();
        self.terminal_order_set = self.terminal_orders.iter().copied().collect();
    }

    /// Prunes retained terminal history to the configured caps. Called on
    /// snapshot load so an older snapshot cannot grow unbounded.
    pub fn trim_terminal_on_load(&mut self) {
        while self.terminal_orders.len() > TERMINAL_ORDER_LIMIT {
            if let Some(old) = self.terminal_orders.pop_front() {
                self.terminal_order_set.remove(&old);
                self.remove_order(old);
            }
        }
        while self.bridge_terminal.len() > TERMINAL_BRIDGE_LIMIT {
            if let Some(old) = self.bridge_terminal.pop_front()
                && let Some(transfer) = self.bridge_transfers.remove(&old)
            {
                match transfer.state {
                    BridgeState::Complete => {
                        self.bridge_complete_count = self.bridge_complete_count.saturating_sub(1);
                    }
                    BridgeState::Failed => {
                        self.bridge_failed_count = self.bridge_failed_count.saturating_sub(1);
                    }
                    _ => {}
                }
                if let Some(ids) = self.bridge_by_user.get_mut(&transfer.user) {
                    ids.remove(&(transfer.created_ms, old));
                }
            }
        }
        // Older snapshots kept a zero-size closed position after a full close,
        // liquidation or settlement. Drop that dead state on load so a long
        // daily chain does not grow without bound. A zero-size position with
        // margin dust is kept so `validate` still reports the accounting bug.
        self.positions
            .retain(|_, position| position.size != Fixed::ZERO || position.margin != Fixed::ZERO);
        let live_contracts: FxHashSet<ContractId> = self
            .positions
            .keys()
            .map(|(_, contract)| *contract)
            .collect();
        self.settlement_cursor
            .retain(|contract, _| live_contracts.contains(contract));
        self.trim_contracts();
        self.trim_settlement_records();
        self.trim_decisions();
        self.trim_transfers();
        self.trim_insurance();
        self.trim_fill_records();
        self.rebuild_derived();
    }

    /// Drops the oldest terminal contracts once the contract cap is exceeded.
    /// Active contracts are never pruned, so a chain that genuinely needs more
    /// than [`TERMINAL_CONTRACT_LIMIT`] live specs keeps them all.
    fn trim_contracts(&mut self) {
        self.trim_contracts_to(TERMINAL_CONTRACT_LIMIT);
    }

    fn trim_contracts_to(&mut self, limit: usize) {
        while self.contracts.len() > limit {
            let oldest = self
                .contracts
                .values()
                .filter(|spec| {
                    matches!(
                        spec.status,
                        ContractStatus::Settled | ContractStatus::Delisted
                    )
                })
                .min_by_key(|spec| (spec.expiry_ts, spec.contract_id))
                .map(|spec| spec.contract_id);
            let Some(contract) = oldest else { break };
            self.remove_contract(contract);
        }
    }

    /// Removes one terminal contract and every derived/history row that is
    /// only reachable through it. Orders are removed before the spec so the
    /// per-target outbox/sequence indexes can still resolve the contract.
    fn remove_contract(&mut self, contract: ContractId) {
        let Some(spec) = self.contracts.get(&contract).cloned() else {
            return;
        };
        let orders: Vec<OrderId> = self
            .orders
            .values()
            .filter(|order| order.contract == contract)
            .map(|order| order.id)
            .collect();
        for order in orders {
            if let Some(order) = self.orders.get(&order).cloned() {
                self.pruned_archive.push(ArchiveRecord::Order {
                    order: Box::new(order),
                });
            }
            self.remove_order(order);
        }
        self.positions.retain(|(_, id), _| *id != contract);
        self.user_positions.retain(|(_, id)| *id != contract);
        self.contract_positions.retain(|(id, _)| *id != contract);
        self.contract_orders.remove(&contract);
        self.contract_open_orders.remove(&contract);
        self.contract_open.remove(&contract);
        self.reduce_reserved.retain(|(_, id, _), _| *id != contract);
        if let Some(settlement) = self.settlements.remove(&contract) {
            self.pruned_archive
                .push(ArchiveRecord::Settlement { settlement });
        }
        let record_keys: Vec<(ContractId, UserId)> = self
            .settlement_records
            .range((contract, 0)..=(contract, UserId::MAX))
            .map(|(key, _)| *key)
            .collect();
        for key in record_keys {
            if let Some(record) = self.settlement_records.remove(&key) {
                if let Some(ids) = self.settlements_by_user.get_mut(&key.1) {
                    ids.remove(&key.0);
                    if ids.is_empty() {
                        self.settlements_by_user.remove(&key.1);
                    }
                }
                self.pruned_archive
                    .push(ArchiveRecord::SettlementRecord { record });
            }
        }
        self.settlement_cursor.remove(&contract);
        let fill_keys: Vec<(u64, u32, OrderId)> = self
            .fill_records
            .iter()
            .filter(|(_, record)| record.contract == contract)
            .map(|(key, _)| *key)
            .collect();
        for key in fill_keys {
            if let Some(record) = self.fill_records.remove(&key)
                && let Some(ids) = self
                    .user_contract_fills
                    .get_mut(&(record.user, record.contract))
            {
                ids.remove(&key);
                if ids.is_empty() {
                    self.user_contract_fills
                        .remove(&(record.user, record.contract));
                }
            }
        }
        if let Some(ids) = self.margin_by_contract.remove(&contract) {
            for id in ids {
                if let Some(decision) = self.margin_decisions.remove(&id) {
                    self.pruned_archive
                        .push(ArchiveRecord::MarginDecision { decision });
                }
            }
        }
        if let Some(ids) = self.liquidation_by_contract.remove(&contract) {
            for id in ids {
                if let Some(decision) = self.liquidation_decisions.remove(&id) {
                    if let Some(ids) = self.liquidation_by_user.get_mut(&decision.user) {
                        ids.remove(&(decision.created_seq, id));
                        if ids.is_empty() {
                            self.liquidation_by_user.remove(&decision.user);
                        }
                    }
                    self.pruned_archive
                        .push(ArchiveRecord::LiquidationDecision { decision });
                }
            }
        }
        self.engine_cursors
            .retain(|(target, _), _| *target != spec.target);
        self.target_status.remove(&spec.target);
        for checkpoint in self.risk_checkpoints.values_mut() {
            checkpoint.marks.retain(|mark| mark.contract != contract);
        }
        self.pruned_archive.push(ArchiveRecord::Contract { spec });
        self.contracts.remove(&contract);
        self.trim_insurance();
    }

    fn trim_settlement_records(&mut self) {
        self.trim_settlement_records_to(SETTLEMENT_RECORD_LIMIT);
    }

    fn trim_settlement_records_to(&mut self, limit: usize) {
        while self.settlement_records.len() > limit {
            let Some(key) = self.settlement_records.keys().next().copied() else {
                break;
            };
            if let Some(record) = self.settlement_records.remove(&key) {
                if let Some(ids) = self.settlements_by_user.get_mut(&key.1) {
                    ids.remove(&key.0);
                    if ids.is_empty() {
                        self.settlements_by_user.remove(&key.1);
                    }
                }
                self.pruned_archive
                    .push(ArchiveRecord::SettlementRecord { record });
            }
        }
    }

    fn trim_decisions(&mut self) {
        self.trim_decisions_to(MARGIN_DECISION_LIMIT, LIQUIDATION_DECISION_LIMIT);
    }

    fn trim_decisions_to(&mut self, margin_limit: usize, liquidation_limit: usize) {
        while self.margin_decisions.len() > margin_limit {
            let Some(id) = self.margin_decisions.keys().next().copied() else {
                break;
            };
            if let Some(decision) = self.margin_decisions.remove(&id) {
                if let Some(ids) = self.margin_by_contract.get_mut(&decision.contract) {
                    ids.remove(&id);
                    if ids.is_empty() {
                        self.margin_by_contract.remove(&decision.contract);
                    }
                }
                self.pruned_archive
                    .push(ArchiveRecord::MarginDecision { decision });
            }
        }
        while self.liquidation_decisions.len() > liquidation_limit {
            let Some(id) = self.liquidation_decisions.keys().next().copied() else {
                break;
            };
            if let Some(decision) = self.liquidation_decisions.remove(&id) {
                if let Some(ids) = self.liquidation_by_contract.get_mut(&decision.contract) {
                    ids.remove(&id);
                    if ids.is_empty() {
                        self.liquidation_by_contract.remove(&decision.contract);
                    }
                }
                if let Some(ids) = self.liquidation_by_user.get_mut(&decision.user) {
                    ids.remove(&(decision.created_seq, id));
                    if ids.is_empty() {
                        self.liquidation_by_user.remove(&decision.user);
                    }
                }
                self.pruned_archive
                    .push(ArchiveRecord::LiquidationDecision { decision });
            }
        }
    }

    fn trim_transfers(&mut self) {
        self.trim_transfers_to(TRANSFER_RECORD_LIMIT);
    }

    fn trim_transfers_to(&mut self, limit: usize) {
        while self.transfers.len() > limit {
            let Some(id) = self.transfers.keys().next().copied() else {
                break;
            };
            if let Some(record) = self.transfers.remove(&id) {
                self.pruned_archive
                    .push(ArchiveRecord::Transfer { id, record });
            }
        }
    }

    /// Drains terminal rows removed since the last call. The state machine
    /// appends them to `--archive-dir`; state and `state_hash` are unaffected.
    pub fn take_pruned_archive(&mut self) -> Vec<ArchiveRecord> {
        std::mem::take(&mut self.pruned_archive)
    }

    /// Removes empty insurance pools that no live contract references. The
    /// hard pool cap is enforced at contract configuration.
    fn trim_insurance(&mut self) {
        let live: FxHashSet<u32> = self
            .contracts
            .values()
            .map(|spec| spec.insurance_pool)
            .collect();
        let pools: Vec<u32> = self.insurance.keys().copied().collect();
        for pool in pools {
            if live.contains(&pool) {
                continue;
            }
            let balance = self
                .insurance
                .get(&pool)
                .map_or(Fixed::ZERO, |fund| fund.balance);
            let account_zero = self
                .accounts
                .iter()
                .filter(|(key, _)| matches!(key, AccountKey::Insurance(id, _) if *id == pool))
                .all(|(_, buckets)| buckets.total() == Fixed::ZERO);
            if balance == Fixed::ZERO && account_zero {
                self.insurance.remove(&pool);
                self.accounts
                    .retain(|key, _| !matches!(key, AccountKey::Insurance(id, _) if *id == pool));
            }
        }
    }

    pub fn state_hash(&self) -> [u8; 32] {
        let bytes = postcard::to_allocvec(&self.canonical()).expect("canonical state encodes");
        blake3::hash(&bytes).into()
    }

    pub fn validate(&self) -> Result<(), String> {
        let total = self
            .accounts
            .values()
            .fold(Fixed::ZERO, |sum, buckets| sum + buckets.total());
        if total != Fixed::ZERO {
            return Err(format!("double-entry balance is {total}, expected zero"));
        }
        let mut expected_held: FxHashMap<(UserId, AssetId), Fixed> = FxHashMap::default();
        for hold in self.holds.values() {
            if hold.amount <= Fixed::ZERO {
                return Err(format!("hold {} has non-positive amount", hold.id));
            }
            *expected_held
                .entry((hold.user, hold.asset))
                .or_insert(Fixed::ZERO) += hold.amount;
        }
        if self.user_positions.len() != self.positions.len()
            || self.contract_positions.len() != self.positions.len()
        {
            return Err(format!(
                "derived position indexes user={} contract={} do not match positions={}",
                self.user_positions.len(),
                self.contract_positions.len(),
                self.positions.len()
            ));
        }
        for (user, contract) in self.positions.keys() {
            if !self.user_positions.contains(&(*user, *contract))
                || !self.contract_positions.contains(&(*contract, *user))
            {
                return Err(format!(
                    "position {user}/{contract} is missing from a derived index"
                ));
            }
        }
        let mut expected_open: FxHashMap<ContractId, (Fixed, u64)> = FxHashMap::default();
        for position in self
            .positions
            .values()
            .filter(|position| position.is_open())
        {
            let entry = expected_open
                .entry(position.contract)
                .or_insert((Fixed::ZERO, 0));
            entry.0 += position.abs_size();
            entry.1 += 1;
        }
        if expected_open != self.contract_open {
            return Err(format!(
                "derived open interest {expected_open:?} does not match contract_open {:?}",
                self.contract_open
            ));
        }
        for position in self.positions.values() {
            if position.margin < Fixed::ZERO {
                return Err(format!(
                    "position {}/{} has negative margin",
                    position.user, position.contract
                ));
            }
            if position.size == Fixed::ZERO && position.margin != Fixed::ZERO {
                return Err(format!(
                    "position {}/{} is closed with residual margin {}",
                    position.user, position.contract, position.margin
                ));
            }
            let spec = self.contracts.get(&position.contract).ok_or_else(|| {
                format!("position references unknown contract {}", position.contract)
            })?;
            if position.margin > Fixed::ZERO {
                *expected_held
                    .entry((position.user, spec.settlement_asset))
                    .or_insert(Fixed::ZERO) += position.margin;
            }
        }
        for (key, buckets) in &self.accounts {
            if let AccountKey::User(user, asset) = key {
                if buckets.available < Fixed::ZERO {
                    return Err(format!("user {user} asset {asset} has negative available"));
                }
                if buckets.held < Fixed::ZERO {
                    return Err(format!("user {user} asset {asset} has negative held"));
                }
                let expected = expected_held
                    .get(&(*user, *asset))
                    .copied()
                    .unwrap_or(Fixed::ZERO);
                if buckets.held != expected {
                    return Err(format!(
                        "user {user} asset {asset} held {} != tracked {expected}",
                        buckets.held
                    ));
                }
            }
        }
        for order in self.orders.values() {
            if !self.contracts.contains_key(&order.contract) {
                return Err(format!("order {} references unknown contract", order.id));
            }
            if order.hold_amount < Fixed::ZERO {
                return Err(format!("order {} has a negative hold", order.id));
            }
            if let Some(client_order_id) = self.client_order_ids.get(&order.id)
                && (client_order_id.is_empty() || client_order_id.len() > 128)
            {
                return Err(format!("invalid client order id for order {}", order.id));
            }
        }
        for order_id in self.client_order_ids.keys() {
            if !self.orders.contains_key(order_id) {
                return Err(format!(
                    "client order id mapping for missing order {order_id}"
                ));
            }
        }
        for settlement in self.settlements.values() {
            if settlement.settlement_price <= Fixed::ZERO {
                return Err(format!(
                    "settlement for contract {} has a non-positive price",
                    settlement.contract
                ));
            }
        }
        for spec in self.contracts.values() {
            if spec.status == ContractStatus::Settled
                && !self.settlements.contains_key(&spec.contract_id)
            {
                return Err(format!(
                    "contract {} is settled without a settlement record",
                    spec.contract_id
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ContractStatus;
    use crate::types::ExerciseStyle;
    use crate::types::MarginMode;
    use crate::types::OptionCommand;
    use crate::types::OptionContractSpec;
    use crate::types::OptionLiquidation;
    use crate::types::OptionMark;
    use crate::types::OptionOutcome;
    use crate::types::OptionPosition;
    use crate::types::OptionPositionState;
    use crate::types::OptionRight;
    use crate::types::OptionRiskCheckpoint;
    use crate::types::OptionRiskPolicy;
    use crate::types::SettlementStyle;
    use crate::types::asset_id;

    fn fee_spec(usd: AssetId, qqq: AssetId) -> OptionContractSpec {
        OptionContractSpec {
            contract_id: 1,
            target: 1,
            symbol_id: 1,
            underlying_id: qqq,
            contract_multiplier: Fixed::from_units(100),
            quote_asset: usd,
            settlement_asset: usd,
            premium_asset: usd,
            expiry_ts: 2_000,
            last_trade_ts: 1_500,
            settlement_ts: 3_000,
            strike: Fixed::from_units(500),
            right: OptionRight::Call,
            exercise_style: ExerciseStyle::European,
            settlement_style: SettlementStyle::Cash,
            price_tick: Fixed::from_units(1) / Fixed::from_units(100),
            qty_step: Fixed::from_units(1),
            min_order: Fixed::from_units(1),
            max_order: Fixed::from_units(1_000),
            max_position: Fixed::from_units(1_000),
            max_exercise: Fixed::from_units(1_000),
            status: ContractStatus::Trading,
            auto_exercise: true,
            price_band_bps: 500,
            max_leverage: 5,
            margin_tiers: Vec::new(),
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::from_units(1) / Fixed::from_units(100),
            exercise_fee_rate: Fixed::ZERO,
            settlement_fee_rate: Fixed::ZERO,
            insurance_pool: 1,
        }
    }

    fn fee_policy(qqq: AssetId) -> OptionRiskPolicy {
        OptionRiskPolicy {
            underlying_id: qqq,
            max_leverage_standard: 5,
            max_leverage_market_maker: 8,
            im_floor_rate: Fixed::from_units(5) / Fixed::from_units(100),
            mm_floor_rate: Fixed::from_units(3) / Fixed::from_units(100),
            im_buffer: Fixed::from_units(1),
            mm_buffer: Fixed::from_units(1),
            max_short_notional_per_account: Fixed::ZERO,
            max_short_contracts_per_contract: Fixed::ZERO,
            max_open_interest_per_contract: Fixed::ZERO,
            close_only_health: Fixed::from_units(5) / Fixed::from_units(10),
            liquidation_health: Fixed::from_units(2) / Fixed::from_units(10),
            liquidation_penalty: Fixed::ZERO,
            max_risk_age_ms: 5_000,
        }
    }

    #[test]
    fn user_events_cover_order_and_collateral_changes() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        state.apply(&OptionCommand::CreditCollateral {
            transfer_id: 1,
            user: 8,
            asset: usd,
            amount: Fixed::from_units(10_000),
        });
        let events = state.take_user_events();
        assert_eq!(1, events.len());
        assert_eq!(8, events[0].user);
        assert_eq!(OptionUserEventKind::RiskChanged, events[0].kind);

        let price = Fixed::from_units(10);
        let volume = Fixed::from_units(1);
        let response = state.apply(&OptionCommand::PlaceOptionIntent {
            order_id: 99,
            client_key: 99,
            user: 8,
            contract: 1,
            side: OrderSide::Buy,
            price,
            volume,
            margin_mode: MarginMode::Standard,
            requested_leverage: 0,
            expected_risk_epoch: 0,
            max_initial_margin: Fixed::ZERO,
            reduce_only: false,
            hold_id: 99,
            now_ms: 1_000,
            engine_order: {
                let mut order = Order::new(
                    matchengine_raft::order_book::OrderSide::Buy,
                    price,
                    volume,
                    0,
                );
                order.symbol_id = 1;
                order
            },
        });
        assert!(
            matches!(response.outcome, OptionOutcome::Intent { .. }),
            "{:?}",
            response.outcome
        );
        let events = state.take_user_events();
        assert!(
            events.iter().any(|event| {
                event.user == 8
                    && event.order_id == Some(99)
                    && event.kind == OptionUserEventKind::OrderChanged
                    && event.contract == 1
            }),
            "{events:?}"
        );

        let overview = state.user_overview(8, 0, 64, 8);
        assert_eq!(8, overview.user);
        assert_eq!(usd, overview.asset);
        assert_eq!(1, overview.orders.len());
        assert_eq!(99, overview.orders[0].order.id);
        assert!(overview.account.held > Fixed::ZERO);
    }

    #[test]
    fn risk_epoch_window_accepts_recent_quotes_and_rejects_stale_or_future() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        state.risk_policies.insert(qqq, fee_policy(qqq));
        let checkpoint = |epoch: u64| OptionRiskCheckpoint {
            underlying_id: qqq,
            underlying_price: Fixed::from_units(500),
            epoch,
            ts_ms: 1_000,
            marks: vec![OptionMark {
                contract: 1,
                mark: Fixed::from_units(100),
                iv: Fixed::ZERO,
                stress_im_per_contract: Fixed::from_units(1_000),
                stress_mm_per_contract: Fixed::from_units(800),
            }],
        };
        state.risk_checkpoints.insert(qqq, checkpoint(10));
        for (user, transfer) in [(7, 1), (8, 2)] {
            state.apply(&OptionCommand::CreditCollateral {
                transfer_id: transfer,
                user,
                asset: usd,
                amount: Fixed::from_units(200_000),
            });
        }
        let place = |order_id: u128, user: u64, side: OrderSide, expected_risk_epoch: u64| {
            OptionCommand::PlaceOptionIntent {
                order_id,
                client_key: order_id,
                user,
                contract: 1,
                side,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(1),
                margin_mode: MarginMode::Standard,
                requested_leverage: 5,
                expected_risk_epoch,
                max_initial_margin: Fixed::ZERO,
                reduce_only: false,
                hold_id: order_id,
                now_ms: 1_000,
                engine_order: option_engine_order(side, 100, 1),
            }
        };
        // Five epochs behind the current checkpoint is the inclusive edge.
        assert!(matches!(
            state.apply(&place(1, 8, OrderSide::Sell, 5)).outcome,
            OptionOutcome::Intent { .. }
        ));
        // Six behind is stale.
        assert_eq!(
            state.apply(&place(2, 8, OrderSide::Sell, 4)).outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::StaleRisk
            }
        );
        // A future epoch is rejected for a short.
        assert_eq!(
            state.apply(&place(3, 8, OrderSide::Sell, 11)).outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::StaleRisk
            }
        );
        // Paid-in-full buys do not depend on the risk checkpoint epoch.
        assert!(matches!(
            state.apply(&place(4, 7, OrderSide::Buy, 1)).outcome,
            OptionOutcome::Intent { .. }
        ));
        state.validate().unwrap();
    }

    #[test]
    fn close_only_blocks_risk_increasing_amends() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        state.apply(&OptionCommand::CreditCollateral {
            transfer_id: 1,
            user: 8,
            asset: usd,
            amount: Fixed::from_units(10_000),
        });
        let price = Fixed::from_units(10);
        let volume = Fixed::from_units(1);
        let placed = state.apply(&OptionCommand::PlaceOptionIntent {
            order_id: 99,
            client_key: 99,
            user: 8,
            contract: 1,
            side: OrderSide::Buy,
            price,
            volume,
            margin_mode: MarginMode::Standard,
            requested_leverage: 0,
            expected_risk_epoch: 0,
            max_initial_margin: Fixed::ZERO,
            reduce_only: false,
            hold_id: 99,
            now_ms: 1_000,
            engine_order: {
                let mut order = Order::new(
                    matchengine_raft::order_book::OrderSide::Buy,
                    price,
                    volume,
                    0,
                );
                order.symbol_id = 1;
                order
            },
        });
        assert!(matches!(placed.outcome, OptionOutcome::Intent { .. }));

        state.contracts.get_mut(&1).unwrap().status = ContractStatus::CloseOnly;
        let rejected = state.apply(&OptionCommand::AmendOptionIntent {
            order_id: 99,
            new_price: Fixed::from_units(11),
            new_volume: volume,
            now_ms: 1_000,
        });
        assert!(matches!(
            rejected.outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::ContractNotTrading
            }
        ));
        assert!(
            state
                .orders
                .get(&99)
                .is_some_and(|order| order.pending_amend.is_none())
        );

        // A reduce-only amend remains allowed during close-only when it closes
        // an existing short position.
        state.positions.insert((8, 1), position(8, -1, 10_000));
        state.user_positions.insert((8, 1));
        state.contract_positions.insert((1, 8));
        state.rebuild_derived();
        state.orders.get_mut(&99).unwrap().reduce_only = true;
        let allowed = state.apply(&OptionCommand::AmendOptionIntent {
            order_id: 99,
            new_price: Fixed::from_units(11),
            new_volume: volume,
            now_ms: 1_000,
        });
        assert!(
            matches!(allowed.outcome, OptionOutcome::Intent { .. }),
            "{:?}",
            allowed.outcome
        );

        // The last-trade cutoff blocks a new-risk amend even if the ledger
        // status still says Trading.
        state.contracts.get_mut(&1).unwrap().status = ContractStatus::Trading;
        state.orders.get_mut(&99).unwrap().reduce_only = false;
        state.orders.get_mut(&99).unwrap().pending_amend = None;
        let late = state.apply(&OptionCommand::AmendOptionIntent {
            order_id: 99,
            new_price: Fixed::from_units(12),
            new_volume: volume,
            now_ms: 2_000,
        });
        assert!(matches!(
            late.outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::ContractNotTrading
            }
        ));
    }

    #[test]
    fn fill_records_capture_both_sides_filters_and_realized_pnl() {
        use matchengine_raft::match_result::EventId;
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        let mut spec = fee_spec(usd, qqq);
        spec.maker_fee_rate = Fixed::from_units(1) / Fixed::from_units(200);
        spec.taker_fee_rate = Fixed::from_units(1) / Fixed::from_units(100);
        state.contracts.insert(1, spec);
        state.risk_policies.insert(qqq, fee_policy(qqq));
        state.risk_checkpoints.insert(
            qqq,
            OptionRiskCheckpoint {
                underlying_id: qqq,
                underlying_price: Fixed::from_units(500),
                epoch: 1,
                ts_ms: 1_000,
                marks: vec![OptionMark {
                    contract: 1,
                    mark: Fixed::from_units(100),
                    iv: Fixed::ZERO,
                    stress_im_per_contract: Fixed::from_units(1_000),
                    stress_mm_per_contract: Fixed::from_units(800),
                }],
            },
        );
        for (user, transfer) in [(7, 1), (8, 2)] {
            assert!(
                state
                    .apply(&OptionCommand::CreditCollateral {
                        transfer_id: transfer,
                        user,
                        asset: usd,
                        amount: Fixed::from_units(200_000),
                    })
                    .is_ok()
            );
        }
        let place = |order_id: u128,
                     user: u64,
                     client_id: &str,
                     side: OrderSide,
                     price: i128,
                     volume: i128,
                     timestamp: u64| {
            let mut engine_order = option_engine_order(side, price, volume);
            engine_order.timestamp = timestamp;
            OptionCommand::PlaceOptionIntentWithClientOrderId {
                order_id,
                client_key: order_id,
                user,
                contract: 1,
                side,
                price: Fixed::from_units(price),
                volume: Fixed::from_units(volume),
                margin_mode: MarginMode::Standard,
                requested_leverage: 5,
                expected_risk_epoch: 0,
                max_initial_margin: Fixed::ZERO,
                reduce_only: false,
                hold_id: order_id,
                now_ms: 1_000,
                client_order_id: client_id.to_string(),
                engine_order,
            }
        };
        // Maker sell (seq 1), taker buy (seq 2), then a closing taker sell
        // (seq 3) that realizes PnL against the long position.
        assert!(
            state
                .apply(&place(200, 8, "sell-1", OrderSide::Sell, 100, 2, 2_222))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(100, 7, "buy-1", OrderSide::Buy, 100, 2, 1_111))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(300, 7, "close-1", OrderSide::Sell, 105, 1, 3_000))
                .is_ok()
        );
        assert!(
            state
                .apply(&OptionCommand::BindOptionOrder {
                    order_id: 200,
                    engine_id: 1,
                    engine_sequence: 1
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&OptionCommand::BindOptionOrder {
                    order_id: 100,
                    engine_id: 1,
                    engine_sequence: 2
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&OptionCommand::BindOptionOrder {
                    order_id: 300,
                    engine_id: 1,
                    engine_sequence: 3
                })
                .is_ok()
        );
        let fill = |log_index: u64,
                    ordinal: u32,
                    order_sequence: u64,
                    counterparty: Option<u64>,
                    side: OrderSide,
                    price: i128,
                    volume: i128,
                    taker_fee: Fixed,
                    maker_fee: Fixed| OptionEvent {
            event_id: EventId { log_index, ordinal },
            kind: OptionEventKind::Fill,
            order_sequence,
            counterparty_sequence: counterparty,
            previous_sequence: None,
            side,
            price: Fixed::from_units(price),
            volume: Fixed::from_units(volume),
            notional: Fixed::from_units(price * volume),
            taker_fee,
            maker_fee,
        };
        let events = vec![
            // Buyer taker at 100; seller maker fee 0.5%.
            fill(
                7,
                3,
                2,
                Some(1),
                OrderSide::Buy,
                100,
                1,
                Fixed::from_units(1),
                Fixed::from_units(1) / Fixed::from_units(2),
            ),
            // Seller taker at 105; buyer maker fee 0.5%.
            fill(
                8,
                0,
                1,
                Some(2),
                OrderSide::Sell,
                105,
                1,
                Fixed::from_units(1),
                Fixed::from_units(1) / Fixed::from_units(2),
            ),
            // Seller taker closes part of the 2-lot long: (105 - 102.5) * 100.
            fill(
                9,
                0,
                3,
                None,
                OrderSide::Sell,
                105,
                1,
                Fixed::from_units(1),
                Fixed::ZERO,
            ),
        ];
        let response = state.apply(&OptionCommand::ApplyOptionEvents {
            target: 1,
            engine_id: 1,
            events: std::sync::Arc::new(events),
        });
        assert!(
            matches!(response.outcome, OptionOutcome::Ingested { applied: 3, .. }),
            "{:?}",
            response.outcome
        );
        let trade_id = |log: u64, ord: u32| log * 1_000 + u64::from(ord);
        let user7 = state.fills_for_user_contract(7, 1, None, None, None, None, 10);
        assert_eq!(3, user7.len());
        assert_eq!(trade_id(9, 0), user7[0].trade_id);
        assert_eq!(Some("close-1"), user7[0].client_order_id.as_deref());
        assert_eq!(OrderSide::Sell, user7[0].side);
        assert_eq!(OptionLiquidity::Taker, user7[0].liquidity);
        assert_eq!(Fixed::from_units(100), user7[0].fee);
        assert_eq!(Fixed::from_units(250), user7[0].realized_pnl);
        assert_eq!(3_000, user7[0].time_ms);
        assert_eq!(Fixed::from_units(10_500), user7[0].notional);
        assert_eq!(0, user7[0].counterparty_order_id);

        assert_eq!(trade_id(8, 0), user7[1].trade_id);
        assert_eq!(100, user7[1].order_id);
        assert_eq!(Some("buy-1"), user7[1].client_order_id.as_deref());
        assert_eq!(OrderSide::Buy, user7[1].side);
        assert_eq!(OptionLiquidity::Maker, user7[1].liquidity);
        assert_eq!(Fixed::from_units(50), user7[1].fee);
        assert_eq!(2_222, user7[1].time_ms);
        assert_eq!(200, user7[1].counterparty_order_id);

        assert_eq!(trade_id(7, 3), user7[2].trade_id);
        assert_eq!(OptionLiquidity::Taker, user7[2].liquidity);
        assert_eq!(Fixed::from_units(100), user7[2].fee);
        assert_eq!(1_111, user7[2].time_ms);
        assert_eq!(200, user7[2].counterparty_order_id);

        let user8 = state.fills_for_user_contract(8, 1, None, None, None, None, 10);
        assert_eq!(2, user8.len());
        assert_eq!(200, user8[0].order_id);
        assert_eq!(OrderSide::Sell, user8[0].side);
        assert_eq!(OptionLiquidity::Taker, user8[0].liquidity);
        assert_eq!(Fixed::from_units(100), user8[0].fee);
        assert_eq!(2_222, user8[0].time_ms);
        assert_eq!(OptionLiquidity::Maker, user8[1].liquidity);
        assert_eq!(Fixed::from_units(50), user8[1].fee);
        assert_eq!(1_111, user8[1].time_ms);

        // orderId filter selects both fills of the same order.
        let by_order = state.fills_for_user_contract(7, 1, Some(100), None, None, None, 10);
        assert_eq!(2, by_order.len());
        assert!(by_order.iter().all(|row| row.order_id == 100));
        // fromId is an inclusive public trade id floor.
        let by_from =
            state.fills_for_user_contract(7, 1, None, Some(trade_id(9, 0)), None, None, 10);
        assert_eq!(1, by_from.len());
        assert_eq!(trade_id(9, 0), by_from[0].trade_id);
        // Time window filters on the replicated fill timestamp.
        let by_time = state.fills_for_user_contract(7, 1, None, None, Some(2_000), Some(2_500), 10);
        assert_eq!(1, by_time.len());
        assert_eq!(trade_id(8, 0), by_time[0].trade_id);
        // Newest-first limit.
        let limited = state.fills_for_user_contract(7, 1, None, None, None, None, 1);
        assert_eq!(1, limited.len());
        assert_eq!(trade_id(9, 0), limited[0].trade_id);

        // Snapshot v5 canonical round-trip preserves every fill row.
        let canonical = state.canonical();
        assert_eq!(5, canonical.fill_records.len());
        let restored = OptionState::from_canonical(canonical);
        assert_eq!(
            state.fills_for_user_contract(7, 1, None, None, None, None, 10),
            restored.fills_for_user_contract(7, 1, None, None, None, None, 10)
        );
        assert_eq!(
            state.fills_for_user_contract(8, 1, None, None, None, None, 10),
            restored.fills_for_user_contract(8, 1, None, None, None, None, 10)
        );
        restored.validate().unwrap();
    }

    fn option_engine_order(side: OrderSide, price: i128, volume: i128) -> Order {
        let engine_side = match side {
            OrderSide::Buy => matchengine_raft::order_book::OrderSide::Buy,
            OrderSide::Sell => matchengine_raft::order_book::OrderSide::Sell,
        };
        let mut order = Order::new(
            engine_side,
            Fixed::from_units(price),
            Fixed::from_units(volume),
            0,
        );
        order.symbol_id = 1;
        order
    }

    #[allow(clippy::too_many_arguments)]
    fn option_fill(
        log_index: u64,
        order_sequence: u64,
        counterparty_sequence: Option<u64>,
        side: OrderSide,
        price: i128,
        volume: i128,
    ) -> OptionEvent {
        OptionEvent {
            event_id: EventId {
                log_index,
                ordinal: 0,
            },
            kind: OptionEventKind::Fill,
            order_sequence,
            counterparty_sequence,
            previous_sequence: None,
            side,
            price: Fixed::from_units(price),
            volume: Fixed::from_units(volume),
            notional: Fixed::from_units(price * volume),
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
        }
    }

    #[test]
    fn amend_with_partial_fill_before_event_keeps_new_open_volume() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        let mut spec = fee_spec(usd, qqq);
        spec.taker_fee_rate = Fixed::ZERO;
        state.contracts.insert(1, spec);
        assert!(matches!(
            state
                .apply(&OptionCommand::CreditCollateral {
                    transfer_id: 1,
                    user: 7,
                    asset: usd,
                    amount: Fixed::from_units(200_000),
                })
                .outcome,
            OptionOutcome::Applied { .. }
        ));
        let price = Fixed::from_units(100);
        let volume = Fixed::from_units(5);
        assert!(matches!(
            state
                .apply(&OptionCommand::PlaceOptionIntent {
                    order_id: 20,
                    client_key: 20,
                    user: 7,
                    contract: 1,
                    side: OrderSide::Buy,
                    price,
                    volume,
                    margin_mode: MarginMode::Standard,
                    requested_leverage: 5,
                    expected_risk_epoch: 0,
                    max_initial_margin: Fixed::ZERO,
                    reduce_only: false,
                    hold_id: 120,
                    now_ms: 1_000,
                    engine_order: option_engine_order(OrderSide::Buy, 100, 5),
                })
                .outcome,
            OptionOutcome::Intent { .. }
        ));
        assert!(
            state
                .apply(&OptionCommand::BindOptionOrder {
                    order_id: 20,
                    engine_id: 1,
                    engine_sequence: 1,
                })
                .is_ok()
        );
        // New open volume is 3 contracts at 98; hold target is 29,400.
        assert!(
            state
                .apply(&OptionCommand::AmendOptionIntent {
                    order_id: 20,
                    new_price: Fixed::from_units(98),
                    new_volume: Fixed::from_units(3),
                    now_ms: 1_000,
                })
                .is_ok()
        );
        assert!(matches!(
            state
                .apply(&OptionCommand::AckAmendDispatch { order_id: 20 })
                .outcome,
            OptionOutcome::Intent { .. }
        ));
        let order = state.orders.get(&20).unwrap();
        assert_eq!(order.price, price);
        assert_eq!(order.engine_sequence, Some(1));
        assert!(order.pending_amend.is_some());
        assert_eq!(state.orders.get(&20).unwrap().id, 20);

        let response = state.apply(&OptionCommand::ApplyOptionEvents {
            target: 1,
            engine_id: 1,
            events: std::sync::Arc::new(vec![
                option_fill(1, 1, None, OrderSide::Buy, 100, 2),
                OptionEvent {
                    event_id: EventId {
                        log_index: 2,
                        ordinal: 0,
                    },
                    kind: OptionEventKind::Amended,
                    order_sequence: 2,
                    counterparty_sequence: None,
                    previous_sequence: Some(1),
                    side: OrderSide::Buy,
                    price: Fixed::from_units(98),
                    volume: Fixed::from_units(3),
                    notional: Fixed::ZERO,
                    taker_fee: Fixed::ZERO,
                    maker_fee: Fixed::ZERO,
                },
            ]),
        });
        assert!(
            matches!(
                response.outcome,
                OptionOutcome::Ingested {
                    applied: 2,
                    skipped: 0,
                    ..
                }
            ),
            "{:?}",
            response.outcome
        );
        let order = state.orders.get(&20).unwrap();
        assert_eq!(order.price, Fixed::from_units(98));
        assert_eq!(order.filled_volume, Fixed::from_units(2));
        assert_eq!(order.volume, Fixed::from_units(5));
        assert_eq!(order.open_volume(), Fixed::from_units(3));
        assert_eq!(order.state, OrderState::PartiallyFilled);
        assert_eq!(order.engine_sequence, Some(2));
        assert!(order.pending_amend.is_none());
        assert_eq!(
            state.order_by_sequence(1, 2).map(|view| view.order.id),
            Some(20)
        );
        assert_eq!(
            state.holds.get(&120).map(|hold| hold.amount),
            Some(Fixed::from_units(29_400))
        );
        assert_eq!(state.available(7, usd), Fixed::from_units(150_600));
        assert_eq!(state.held(7, usd), Fixed::from_units(29_400));
        assert_eq!(state.position(7, 1).unwrap().size, Fixed::from_units(2));
        state.validate().unwrap();
    }

    #[test]
    fn late_fill_after_early_cancel_settlement_does_not_resurrect_and_takes_margin() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        let mut spec = fee_spec(usd, qqq);
        spec.taker_fee_rate = Fixed::ZERO;
        spec.maker_fee_rate = Fixed::ZERO;
        state.contracts.insert(1, spec);
        state.risk_policies.insert(qqq, fee_policy(qqq));
        state.risk_checkpoints.insert(
            qqq,
            OptionRiskCheckpoint {
                underlying_id: qqq,
                underlying_price: Fixed::from_units(500),
                epoch: 1,
                ts_ms: 1_000,
                marks: vec![OptionMark {
                    contract: 1,
                    mark: Fixed::from_units(100),
                    iv: Fixed::ZERO,
                    stress_im_per_contract: Fixed::from_units(10_000),
                    stress_mm_per_contract: Fixed::from_units(3_000),
                }],
            },
        );
        state.apply(&OptionCommand::CreditCollateral {
            transfer_id: 1,
            user: 8,
            asset: usd,
            amount: Fixed::from_units(200_000),
        });
        // A resting short: two contracts, hold 20,000.
        let placed = state.apply(&OptionCommand::PlaceOptionIntent {
            order_id: 30,
            client_key: 30,
            user: 8,
            contract: 1,
            side: OrderSide::Sell,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(2),
            margin_mode: MarginMode::Standard,
            requested_leverage: 5,
            expected_risk_epoch: 1,
            max_initial_margin: Fixed::ZERO,
            reduce_only: false,
            hold_id: 130,
            now_ms: 1_000,
            engine_order: option_engine_order(OrderSide::Sell, 100, 2),
        });
        assert!(
            matches!(placed.outcome, OptionOutcome::Intent { .. }),
            "{:?}",
            placed.outcome
        );
        assert_eq!(state.held(8, usd), Fixed::from_units(20_000));
        state.apply(&OptionCommand::BindOptionOrder {
            order_id: 30,
            engine_id: 1,
            engine_sequence: 1,
        });
        // Dispatcher settles the cancel response before the ingestor consumes
        // an earlier fill.
        assert!(matches!(
            state
                .apply(&OptionCommand::CancelOptionOrder { order_id: 30 })
                .outcome,
            OptionOutcome::Intent { .. }
        ));
        assert_eq!(state.orders.get(&30).unwrap().state, OrderState::Cancelled);
        assert_eq!(state.held(8, usd), Fixed::ZERO);

        let response = state.apply(&OptionCommand::ApplyOptionEvents {
            target: 1,
            engine_id: 1,
            events: std::sync::Arc::new(vec![option_fill(1, 1, None, OrderSide::Sell, 100, 1)]),
        });
        assert!(
            matches!(response.outcome, OptionOutcome::Ingested { applied: 1, .. }),
            "{:?}",
            response.outcome
        );
        let order = state.orders.get(&30).unwrap();
        assert_eq!(order.state, OrderState::Cancelled);
        assert_eq!(order.filled_volume, Fixed::from_units(1));
        assert_eq!(order.open_volume(), Fixed::from_units(1));
        let position = state.position(8, 1).unwrap();
        assert_eq!(position.size, Fixed::from_units(-1));
        assert_eq!(position.margin, Fixed::from_units(10_000));
        assert_eq!(state.held(8, usd), Fixed::from_units(10_000));
        // 200,000 + 10,000 premium credit - 10,000 margin moved to held.
        assert_eq!(state.available(8, usd), Fixed::from_units(200_000));

        // A second pre-cancel fill completes the order; it becomes Filled.
        let response = state.apply(&OptionCommand::ApplyOptionEvents {
            target: 1,
            engine_id: 1,
            events: std::sync::Arc::new(vec![option_fill(2, 1, None, OrderSide::Sell, 100, 1)]),
        });
        assert!(
            matches!(response.outcome, OptionOutcome::Ingested { applied: 1, .. }),
            "{:?}",
            response.outcome
        );
        let order = state.orders.get(&30).unwrap();
        assert_eq!(order.state, OrderState::Filled);
        assert_eq!(order.filled_volume, Fixed::from_units(2));
        assert_eq!(state.position(8, 1).unwrap().size, Fixed::from_units(-2));
        assert_eq!(state.held(8, usd), Fixed::from_units(20_000));
        assert_eq!(state.available(8, usd), Fixed::from_units(200_000));
        state.validate().unwrap();
    }

    #[test]
    fn cancel_waits_for_amended_event_then_terminates_the_new_sequence() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        let mut spec = fee_spec(usd, qqq);
        spec.taker_fee_rate = Fixed::ZERO;
        state.contracts.insert(1, spec);
        state.apply(&OptionCommand::CreditCollateral {
            transfer_id: 1,
            user: 7,
            asset: usd,
            amount: Fixed::from_units(200_000),
        });
        state.apply(&OptionCommand::PlaceOptionIntent {
            order_id: 40,
            client_key: 40,
            user: 7,
            contract: 1,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(2),
            margin_mode: MarginMode::Standard,
            requested_leverage: 5,
            expected_risk_epoch: 0,
            max_initial_margin: Fixed::ZERO,
            reduce_only: false,
            hold_id: 140,
            now_ms: 1_000,
            engine_order: option_engine_order(OrderSide::Buy, 100, 2),
        });
        state.apply(&OptionCommand::BindOptionOrder {
            order_id: 40,
            engine_id: 1,
            engine_sequence: 1,
        });
        assert!(
            state
                .apply(&OptionCommand::AmendOptionIntent {
                    order_id: 40,
                    new_price: Fixed::from_units(98),
                    new_volume: Fixed::from_units(1),
                    now_ms: 1_000,
                })
                .is_ok()
        );
        state.apply(&OptionCommand::AckAmendDispatch { order_id: 40 });
        let cancel = state.apply(&OptionCommand::CancelOptionIntent { order_id: 40 });
        assert!(
            matches!(cancel.outcome, OptionOutcome::Intent { .. }),
            "{:?}",
            cancel.outcome
        );
        let order = state.orders.get(&40).unwrap();
        assert!(order.cancel_pending);
        assert!(order.pending_amend.is_some());
        assert_eq!(order.price, Fixed::from_units(100));
        assert_eq!(order.engine_sequence, Some(1));
        assert_eq!(state.held(7, usd), Fixed::from_units(9_800));

        let response = state.apply(&OptionCommand::ApplyOptionEvents {
            target: 1,
            engine_id: 1,
            events: std::sync::Arc::new(vec![OptionEvent {
                event_id: EventId {
                    log_index: 1,
                    ordinal: 0,
                },
                kind: OptionEventKind::Amended,
                order_sequence: 2,
                counterparty_sequence: None,
                previous_sequence: Some(1),
                side: OrderSide::Buy,
                price: Fixed::from_units(98),
                volume: Fixed::from_units(1),
                notional: Fixed::ZERO,
                taker_fee: Fixed::ZERO,
                maker_fee: Fixed::ZERO,
            }]),
        });
        assert!(
            matches!(response.outcome, OptionOutcome::Ingested { applied: 1, .. }),
            "{:?}",
            response.outcome
        );
        let order = state.orders.get(&40).unwrap();
        assert_eq!(order.price, Fixed::from_units(98));
        assert_eq!(order.volume, Fixed::from_units(1));
        assert_eq!(order.engine_sequence, Some(2));
        assert!(order.pending_amend.is_none());
        assert!(order.cancel_pending);
        assert!(state.order_by_sequence(1, 1).is_none());
        assert_eq!(state.order_by_sequence(1, 2).unwrap().order.id, 40);

        let response = state.apply(&OptionCommand::ApplyOptionEvents {
            target: 1,
            engine_id: 1,
            events: std::sync::Arc::new(vec![OptionEvent {
                event_id: EventId {
                    log_index: 2,
                    ordinal: 0,
                },
                kind: OptionEventKind::Cancelled,
                order_sequence: 2,
                counterparty_sequence: None,
                previous_sequence: None,
                side: OrderSide::Buy,
                price: Fixed::from_units(98),
                volume: Fixed::from_units(1),
                notional: Fixed::ZERO,
                taker_fee: Fixed::ZERO,
                maker_fee: Fixed::ZERO,
            }]),
        });
        assert!(
            matches!(response.outcome, OptionOutcome::Ingested { applied: 1, .. }),
            "{:?}",
            response.outcome
        );
        let order = state.orders.get(&40).unwrap();
        assert_eq!(order.state, OrderState::Cancelled);
        assert_eq!(state.available(7, usd), Fixed::from_units(200_000));
        assert_eq!(state.held(7, usd), Fixed::ZERO);
        state.validate().unwrap();
    }

    #[test]
    fn cancel_before_amend_dispatch_releases_delta_and_queues_cancel() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        let mut spec = fee_spec(usd, qqq);
        spec.taker_fee_rate = Fixed::ZERO;
        state.contracts.insert(1, spec);
        state.apply(&OptionCommand::CreditCollateral {
            transfer_id: 1,
            user: 7,
            asset: usd,
            amount: Fixed::from_units(200_000),
        });
        state.apply(&OptionCommand::PlaceOptionIntent {
            order_id: 50,
            client_key: 50,
            user: 7,
            contract: 1,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(2),
            margin_mode: MarginMode::Standard,
            requested_leverage: 5,
            expected_risk_epoch: 0,
            max_initial_margin: Fixed::ZERO,
            reduce_only: false,
            hold_id: 150,
            now_ms: 1_000,
            engine_order: option_engine_order(OrderSide::Buy, 100, 2),
        });
        state.apply(&OptionCommand::BindOptionOrder {
            order_id: 50,
            engine_id: 1,
            engine_sequence: 1,
        });
        assert!(
            state
                .apply(&OptionCommand::AmendOptionIntent {
                    order_id: 50,
                    new_price: Fixed::from_units(98),
                    new_volume: Fixed::from_units(1),
                    now_ms: 1_000,
                })
                .is_ok()
        );
        assert_eq!(state.held(7, usd), Fixed::from_units(9_800));
        let response = state.apply(&OptionCommand::CancelOptionIntent { order_id: 50 });
        assert!(matches!(response.outcome, OptionOutcome::Intent { .. }));
        let order = state.orders.get(&50).unwrap();
        assert!(order.pending_amend.is_none());
        assert!(order.cancel_pending);
        assert_eq!(order.price, Fixed::from_units(100));
        assert_eq!(order.volume, Fixed::from_units(2));
        assert_eq!(state.held(7, usd), Fixed::from_units(20_000));
        assert_eq!(
            state.outbox.get(&(50, OutboxKind::Cancel)).map(|r| r.state),
            Some(OutboxState::Pending)
        );

        // #63b: an engine cancel rejection clears cancel_pending and retires
        // the outbox record without closing the order or releasing its hold.
        let rejected = state.apply(&OptionCommand::RejectCancelIntent { order_id: 50 });
        assert!(
            matches!(rejected.outcome, OptionOutcome::Intent { .. }),
            "{:?}",
            rejected.outcome
        );
        let order = state.orders.get(&50).unwrap();
        assert_eq!(order.state, OrderState::Open);
        assert!(!order.cancel_pending);
        assert_eq!(order.price, Fixed::from_units(100));
        assert_eq!(order.volume, Fixed::from_units(2));
        assert_eq!(state.held(7, usd), Fixed::from_units(20_000));
        assert_eq!(
            state.outbox.get(&(50, OutboxKind::Cancel)).map(|r| r.state),
            Some(OutboxState::Dead)
        );
        state.validate().unwrap();
    }

    #[test]
    fn ack_amend_dispatch_at_binds_new_sequence_and_supersedes_pending_amend() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        let mut spec = fee_spec(usd, qqq);
        spec.taker_fee_rate = Fixed::ZERO;
        state.contracts.insert(1, spec);
        state.apply(&OptionCommand::CreditCollateral {
            transfer_id: 1,
            user: 7,
            asset: usd,
            amount: Fixed::from_units(200_000),
        });
        state.apply(&OptionCommand::PlaceOptionIntent {
            order_id: 41,
            client_key: 41,
            user: 7,
            contract: 1,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(2),
            margin_mode: MarginMode::Standard,
            requested_leverage: 5,
            expected_risk_epoch: 0,
            max_initial_margin: Fixed::ZERO,
            reduce_only: false,
            hold_id: 141,
            now_ms: 1_000,
            engine_order: option_engine_order(OrderSide::Buy, 100, 2),
        });
        state.apply(&OptionCommand::BindOptionOrder {
            order_id: 41,
            engine_id: 1,
            engine_sequence: 1,
        });
        assert!(
            state
                .apply(&OptionCommand::AmendOptionIntent {
                    order_id: 41,
                    new_price: Fixed::from_units(98),
                    new_volume: Fixed::from_units(1),
                    now_ms: 1_000,
                })
                .is_ok()
        );
        assert!(matches!(
            state
                .apply(&OptionCommand::AckAmendDispatchAt {
                    order_id: 41,
                    engine_sequence: 2,
                })
                .outcome,
            OptionOutcome::Intent { .. }
        ));
        let order = state.orders.get(&41).unwrap();
        assert!(order.pending_amend.is_some());
        assert_eq!(order.price, Fixed::from_units(100));
        assert_eq!(order.engine_sequence, Some(2));
        // Both the old (for fills ordered before the amend) and new sequence
        // resolve to the order until the `Amended` event confirms the terms.
        assert_eq!(state.order_by_sequence(1, 1).unwrap().order.id, 41);
        assert_eq!(state.order_by_sequence(1, 2).unwrap().order.id, 41);

        let cancel = state.apply(&OptionCommand::CancelOptionIntent { order_id: 41 });
        assert!(matches!(cancel.outcome, OptionOutcome::Intent { .. }));
        let order = state.orders.get(&41).unwrap();
        assert!(order.cancel_pending);
        assert!(order.pending_amend.is_some());
        assert_eq!(order.engine_sequence, Some(2));

        // If the ordered event arrives it confirms the amended terms and
        // retires the superseded old sequence while the cancel stays queued.
        let response = state.apply(&OptionCommand::ApplyOptionEvents {
            target: 1,
            engine_id: 1,
            events: std::sync::Arc::new(vec![OptionEvent {
                event_id: EventId {
                    log_index: 2,
                    ordinal: 0,
                },
                kind: OptionEventKind::Amended,
                order_sequence: 2,
                counterparty_sequence: None,
                previous_sequence: Some(1),
                side: OrderSide::Buy,
                price: Fixed::from_units(98),
                volume: Fixed::from_units(1),
                notional: Fixed::ZERO,
                taker_fee: Fixed::ZERO,
                maker_fee: Fixed::ZERO,
            }]),
        });
        assert!(matches!(
            response.outcome,
            OptionOutcome::Ingested { applied: 1, .. }
        ));
        let order = state.orders.get(&41).unwrap();
        assert_eq!(order.price, Fixed::from_units(98));
        assert_eq!(order.volume, Fixed::from_units(1));
        assert!(order.pending_amend.is_none());
        assert!(order.cancel_pending);
        assert!(state.order_by_sequence(1, 1).is_none());
        assert_eq!(state.order_by_sequence(1, 2).unwrap().order.id, 41);
        // A cancel response can now terminate the order and retire outboxes.
        assert!(matches!(
            state
                .apply(&OptionCommand::CancelOptionOrder { order_id: 41 })
                .outcome,
            OptionOutcome::Intent { .. }
        ));
        assert_eq!(state.orders.get(&41).unwrap().state, OrderState::Cancelled);
        assert_eq!(
            state.outbox.get(&(41, OutboxKind::Cancel)).map(|r| r.state),
            Some(OutboxState::Done)
        );
        assert_eq!(
            state.outbox.get(&(41, OutboxKind::Amend)).map(|r| r.state),
            Some(OutboxState::Done)
        );
        assert_eq!(state.held(7, usd), Fixed::ZERO);
        state.validate().unwrap();
    }

    #[test]
    fn snapshot_preserves_old_sequence_until_the_amended_event_confirms() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        let mut spec = fee_spec(usd, qqq);
        spec.taker_fee_rate = Fixed::ZERO;
        state.contracts.insert(1, spec);
        state.apply(&OptionCommand::CreditCollateral {
            transfer_id: 1,
            user: 7,
            asset: usd,
            amount: Fixed::from_units(200_000),
        });
        state.apply(&OptionCommand::PlaceOptionIntent {
            order_id: 60,
            client_key: 60,
            user: 7,
            contract: 1,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(2),
            margin_mode: MarginMode::Standard,
            requested_leverage: 5,
            expected_risk_epoch: 0,
            max_initial_margin: Fixed::ZERO,
            reduce_only: false,
            hold_id: 160,
            now_ms: 1_000,
            engine_order: option_engine_order(OrderSide::Buy, 100, 2),
        });
        state.apply(&OptionCommand::BindOptionOrder {
            order_id: 60,
            engine_id: 1,
            engine_sequence: 1,
        });
        assert!(
            state
                .apply(&OptionCommand::AmendOptionIntent {
                    order_id: 60,
                    new_price: Fixed::from_units(98),
                    new_volume: Fixed::from_units(1),
                    now_ms: 1_000,
                })
                .is_ok()
        );
        state.apply(&OptionCommand::AckAmendDispatch { order_id: 60 });

        // A restart/snapshot rebuild before the ordered Amended event must
        // still resolve the old engine sequence to this order.
        let mut state = OptionState::from_canonical(state.canonical());
        assert_eq!(
            state.order_by_sequence(1, 1).map(|view| view.order.id),
            Some(60)
        );
        assert!(state.order_by_sequence(1, 2).is_none());
        assert!(state.orders.get(&60).unwrap().pending_amend.is_some());

        let response = state.apply(&OptionCommand::ApplyOptionEvents {
            target: 1,
            engine_id: 1,
            events: std::sync::Arc::new(vec![
                option_fill(1, 1, None, OrderSide::Buy, 100, 1),
                OptionEvent {
                    event_id: EventId {
                        log_index: 2,
                        ordinal: 0,
                    },
                    kind: OptionEventKind::Amended,
                    order_sequence: 2,
                    counterparty_sequence: None,
                    previous_sequence: Some(1),
                    side: OrderSide::Buy,
                    price: Fixed::from_units(98),
                    volume: Fixed::from_units(1),
                    notional: Fixed::ZERO,
                    taker_fee: Fixed::ZERO,
                    maker_fee: Fixed::ZERO,
                },
            ]),
        });
        assert!(
            matches!(
                response.outcome,
                OptionOutcome::Ingested {
                    applied: 2,
                    skipped: 0,
                    ..
                }
            ),
            "{:?}",
            response.outcome
        );
        let order = state.orders.get(&60).unwrap();
        assert_eq!(order.filled_volume, Fixed::from_units(1));
        assert_eq!(order.volume, Fixed::from_units(2));
        assert_eq!(order.open_volume(), Fixed::from_units(1));
        assert_eq!(order.state, OrderState::PartiallyFilled);
        assert_eq!(order.engine_sequence, Some(2));
        assert_eq!(
            state.order_by_sequence(1, 2).map(|view| view.order.id),
            Some(60)
        );
        assert!(state.order_by_sequence(1, 1).is_none());
        state.validate().unwrap();
    }

    #[test]
    fn liquidation_penalty_funds_the_insurance_pool() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        let mut policy = fee_policy(qqq);
        policy.liquidation_penalty = Fixed::from_units(1) / Fixed::from_units(100);
        state.risk_policies.insert(qqq, policy);
        state.risk_checkpoints.insert(
            qqq,
            OptionRiskCheckpoint {
                underlying_id: qqq,
                underlying_price: Fixed::from_units(500),
                epoch: 1,
                ts_ms: 1_000,
                marks: vec![OptionMark {
                    contract: 1,
                    mark: Fixed::from_units(200),
                    iv: Fixed::from_units(2) / Fixed::from_units(10),
                    stress_im_per_contract: Fixed::from_units(4_000_000),
                    stress_mm_per_contract: Fixed::from_units(3_000_000),
                }],
            },
        );
        state.accounts.insert(
            AccountKey::user(8, usd),
            Buckets {
                available: Fixed::from_units(500_000),
                held: Fixed::from_units(10_000),
            },
        );
        state.accounts.insert(
            AccountKey::insurance(1, usd),
            Buckets {
                available: Fixed::from_units(50_000),
                held: Fixed::ZERO,
            },
        );
        state.insurance.insert(
            1,
            InsuranceFund {
                pool: 1,
                balance: Fixed::from_units(50_000),
            },
        );
        state.positions.insert(
            (8, 1),
            OptionPosition {
                user: 8,
                contract: 1,
                size: -Fixed::from_units(1),
                entry_price: Fixed::from_units(100),
                margin: Fixed::from_units(10_000),
                realized_pnl: Fixed::ZERO,
                im_per_contract: Fixed::from_units(10_000),
                mm_per_contract: Fixed::from_units(3_000),
                risk_epoch: 1,
                margin_mode: MarginMode::Standard,
                requested_leverage: 5,
                state: OptionPositionState::Open,
                opened_seq: 1,
                updated_seq: 4,
            },
        );
        state.user_positions.insert((8, 1));
        state.contract_positions.insert((1, 8));
        state.rebuild_derived();

        let response = state.apply(&OptionCommand::LiquidateOptionPosition {
            decision_id: 8,
            user: 8,
            contract: 1,
            position_seq: 4,
            mark_epoch: 1,
            execution_price: Fixed::from_units(200),
            reason: "margin_call".to_string(),
            evidence: "penalty".to_string(),
            now_ms: 1_000,
        });
        match response.outcome {
            OptionOutcome::Liquidated {
                penalty,
                insurance_draw,
                shortfall,
                ..
            } => {
                // 1% of the 200,000 closed notional, paid after cost and fee.
                assert_eq!(penalty, Fixed::from_units(200));
                assert_eq!(insurance_draw, Fixed::ZERO);
                assert_eq!(shortfall, Fixed::ZERO);
            }
            other => panic!("expected liquidation, got {other:?}"),
        }
        assert_eq!(
            state.account_view(8, usd).available,
            Fixed::from_units(489_600)
        );
        assert_eq!(state.account_view(8, usd).held, Fixed::ZERO);
        assert_eq!(
            state.insurance_account(1, usd).available,
            Fixed::from_units(50_200)
        );
        assert_eq!(
            state.insurance.get(&1).unwrap().balance,
            Fixed::from_units(50_200)
        );
        assert_eq!(state.fee(usd).available, Fixed::from_units(200));
        assert_eq!(state.clearing(usd).available, Fixed::from_units(20_000));
        assert_eq!(
            state.liquidation(8).expect("liquidation record").penalty,
            Fixed::from_units(200)
        );
    }

    #[test]
    fn unpaid_liquidation_penalty_joins_the_shortfall() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        let mut policy = fee_policy(qqq);
        policy.liquidation_penalty = Fixed::from_units(1) / Fixed::from_units(100);
        state.risk_policies.insert(qqq, policy);
        state.risk_checkpoints.insert(
            qqq,
            OptionRiskCheckpoint {
                underlying_id: qqq,
                underlying_price: Fixed::from_units(500),
                epoch: 1,
                ts_ms: 1_000,
                marks: vec![OptionMark {
                    contract: 1,
                    mark: Fixed::from_units(2_000),
                    iv: Fixed::from_units(2) / Fixed::from_units(10),
                    stress_im_per_contract: Fixed::from_units(4_000_000),
                    stress_mm_per_contract: Fixed::from_units(3_000_000),
                }],
            },
        );
        state.accounts.insert(
            AccountKey::user(8, usd),
            Buckets {
                available: Fixed::from_units(100_000),
                held: Fixed::from_units(10_000),
            },
        );
        state.accounts.insert(
            AccountKey::insurance(1, usd),
            Buckets {
                available: Fixed::from_units(50_000),
                held: Fixed::ZERO,
            },
        );
        state.insurance.insert(
            1,
            InsuranceFund {
                pool: 1,
                balance: Fixed::from_units(50_000),
            },
        );
        state.positions.insert(
            (8, 1),
            OptionPosition {
                user: 8,
                contract: 1,
                size: -Fixed::from_units(1),
                entry_price: Fixed::from_units(100),
                margin: Fixed::from_units(10_000),
                realized_pnl: Fixed::ZERO,
                im_per_contract: Fixed::from_units(10_000),
                mm_per_contract: Fixed::from_units(3_000),
                risk_epoch: 1,
                margin_mode: MarginMode::Standard,
                requested_leverage: 5,
                state: OptionPositionState::Open,
                opened_seq: 1,
                updated_seq: 4,
            },
        );
        state.user_positions.insert((8, 1));
        state.contract_positions.insert((1, 8));
        state.rebuild_derived();

        let response = state.apply(&OptionCommand::LiquidateOptionPosition {
            decision_id: 9,
            user: 8,
            contract: 1,
            position_seq: 4,
            mark_epoch: 1,
            execution_price: Fixed::from_units(2_000),
            reason: "margin_call".to_string(),
            evidence: "penalty shortfall".to_string(),
            now_ms: 1_000,
        });
        match response.outcome {
            OptionOutcome::Liquidated {
                penalty,
                insurance_draw,
                shortfall,
                ..
            } => {
                // Cost 200,000 + fee 2,000 + penalty 2,000; 110,000 available
                // pays the cost, so the 2,000 penalty is unpaid and joins the
                // 94,000 deficit. The 50,000 pool leaves 44,000 shortfall.
                assert_eq!(penalty, Fixed::ZERO);
                assert_eq!(insurance_draw, Fixed::from_units(50_000));
                assert_eq!(shortfall, Fixed::from_units(44_000));
            }
            other => panic!("expected liquidation, got {other:?}"),
        }
        assert_eq!(
            state.liquidation(9).expect("liquidation record").penalty,
            Fixed::ZERO
        );
        assert_eq!(state.insurance_account(1, usd).available, Fixed::ZERO);
    }

    #[test]
    fn liquidation_fee_is_paid_before_insurance_and_shortfall() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        state.risk_policies.insert(qqq, fee_policy(qqq));
        state.risk_checkpoints.insert(
            qqq,
            OptionRiskCheckpoint {
                underlying_id: qqq,
                underlying_price: Fixed::from_units(500),
                epoch: 1,
                ts_ms: 1_000,
                marks: vec![OptionMark {
                    contract: 1,
                    mark: Fixed::from_units(2_000),
                    iv: Fixed::from_units(2) / Fixed::from_units(10),
                    stress_im_per_contract: Fixed::from_units(4_000_000),
                    stress_mm_per_contract: Fixed::from_units(3_000_000),
                }],
            },
        );
        state.accounts.insert(
            AccountKey::user(8, usd),
            Buckets {
                available: Fixed::from_units(100_000),
                held: Fixed::from_units(10_000),
            },
        );
        state.accounts.insert(
            AccountKey::insurance(1, usd),
            Buckets {
                available: Fixed::from_units(50_000),
                held: Fixed::ZERO,
            },
        );
        state.insurance.insert(
            1,
            InsuranceFund {
                pool: 1,
                balance: Fixed::from_units(50_000),
            },
        );
        state.positions.insert(
            (8, 1),
            OptionPosition {
                user: 8,
                contract: 1,
                size: -Fixed::from_units(1),
                entry_price: Fixed::from_units(100),
                margin: Fixed::from_units(10_000),
                realized_pnl: Fixed::ZERO,
                im_per_contract: Fixed::from_units(10_000),
                mm_per_contract: Fixed::from_units(3_000),
                risk_epoch: 1,
                margin_mode: MarginMode::Standard,
                requested_leverage: 5,
                state: OptionPositionState::Open,
                opened_seq: 1,
                updated_seq: 4,
            },
        );
        state.user_positions.insert((8, 1));
        state.contract_positions.insert((1, 8));
        state.rebuild_derived();

        let command = OptionCommand::LiquidateOptionPosition {
            decision_id: 7,
            user: 8,
            contract: 1,
            position_seq: 4,
            mark_epoch: 1,
            execution_price: Fixed::from_units(2_000),
            reason: "margin_call".to_string(),
            evidence: "fee waterfall".to_string(),
            now_ms: 1_000,
        };
        // Settlement owns the position once it starts.
        state.contracts.get_mut(&1).unwrap().status = ContractStatus::Settling;
        assert!(matches!(
            state.apply(&command).outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::ContractNotTrading
            }
        ));
        state.contracts.get_mut(&1).unwrap().status = ContractStatus::Trading;
        let response = state.apply(&command);

        match response.outcome {
            OptionOutcome::Liquidated {
                contracts,
                margin_released,
                execution_price,
                bankruptcy_price,
                insurance_draw,
                shortfall,
                ..
            } => {
                assert_eq!(contracts, Fixed::from_units(1));
                assert_eq!(margin_released, Fixed::from_units(10_000));
                assert_eq!(execution_price, Fixed::from_units(2_000));
                assert_eq!(bankruptcy_price, Fixed::from_units(1_200));
                assert_eq!(insurance_draw, Fixed::from_units(50_000));
                assert_eq!(shortfall, Fixed::from_units(42_000));
            }
            other => panic!("expected liquidation, got {other:?}"),
        }

        // The 1% taker fee is charged after the close cost; with no cash left
        // it joins the insurance/shortfall waterfall instead of creating a
        // negative user balance.
        assert_eq!(state.account_view(8, usd).available, Fixed::ZERO);
        assert_eq!(state.account_view(8, usd).held, Fixed::ZERO);
        assert_eq!(state.fee(usd).available, Fixed::ZERO);
        assert_eq!(state.clearing(usd).available, Fixed::from_units(160_000));
        assert_eq!(state.insurance_account(1, usd).available, Fixed::ZERO);
        let record: OptionLiquidation = state.liquidation(7).expect("liquidation record");
        assert_eq!(record.cost, Fixed::from_units(200_000));
        assert_eq!(record.fee, Fixed::from_units(2_000));
        assert_eq!(record.insurance_draw, Fixed::from_units(50_000));
        assert_eq!(record.shortfall, Fixed::from_units(42_000));
        // The liquidated position is dead state, not a zero-size row.
        assert!(state.position(8, 1).is_none());
        assert!(!state.user_positions.contains(&(8, 1)));
    }

    fn intent(id: u128, user: u64, side: OrderSide) -> OrderIntent {
        let engine_side = match side {
            OrderSide::Buy => matchengine_raft::order_book::OrderSide::Buy,
            OrderSide::Sell => matchengine_raft::order_book::OrderSide::Sell,
        };
        let mut engine_order =
            Order::new(engine_side, Fixed::from_units(100), Fixed::from_units(1), 0);
        engine_order.symbol_id = 1;
        OrderIntent {
            id,
            client_key: id,
            user,
            contract: 1,
            side,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            filled_volume: Fixed::ZERO,
            reduce_only: false,
            margin_mode: MarginMode::Standard,
            requested_leverage: 5,
            risk_epoch: 1,
            im_per_contract: Fixed::from_units(10_000),
            mm_per_contract: Fixed::from_units(3_000),
            max_initial_margin: Fixed::ZERO,
            hold_id: 0,
            hold_asset: asset_id("USD"),
            hold_amount: Fixed::ZERO,
            state: OrderState::Open,
            cancel_pending: false,
            pending_amend: None,
            engine_id: None,
            engine_sequence: None,
            engine_order,
            created_seq: 1,
            updated_seq: 1,
        }
    }

    fn position(user: u64, size: i128, margin: i128) -> OptionPosition {
        OptionPosition {
            user,
            contract: 1,
            size: Fixed::from_units(size),
            entry_price: Fixed::from_units(100),
            margin: Fixed::from_units(margin),
            realized_pnl: Fixed::ZERO,
            im_per_contract: Fixed::from_units(10_000),
            mm_per_contract: Fixed::from_units(3_000),
            risk_epoch: 1,
            margin_mode: MarginMode::Standard,
            requested_leverage: 5,
            state: OptionPositionState::Open,
            opened_seq: 1,
            updated_seq: 4,
        }
    }

    fn liquidation_record(id: u128, user: u64, seq: u64) -> OptionLiquidation {
        OptionLiquidation {
            decision_id: id,
            user,
            contract: 1,
            position_seq: 1,
            mark_epoch: 1,
            mark: Fixed::from_units(100),
            execution_price: Fixed::from_units(100),
            bankruptcy_price: Fixed::from_units(50),
            contracts: Fixed::from_units(1),
            margin_released: Fixed::ZERO,
            cost: Fixed::ZERO,
            fee: Fixed::ZERO,
            insurance_draw: Fixed::ZERO,
            shortfall: Fixed::ZERO,
            reason: "test".to_string(),
            evidence: "test".to_string(),
            created_seq: seq,
            penalty: Fixed::ZERO,
        }
    }

    #[test]
    fn outbox_claims_include_expired_contracts_for_removed_targets() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        assert!(matches!(
            state
                .apply(&OptionCommand::CreditCollateral {
                    transfer_id: 1,
                    user: 8,
                    asset: usd,
                    amount: Fixed::from_units(10_000),
                })
                .outcome,
            OptionOutcome::Applied { .. }
        ));
        let price = Fixed::from_units(10);
        let volume = Fixed::from_units(1);
        let mut engine_order = Order::new(
            matchengine_raft::order_book::OrderSide::Buy,
            price,
            volume,
            0,
        );
        engine_order.symbol_id = 1;
        assert!(matches!(
            state
                .apply(&OptionCommand::PlaceOptionIntent {
                    order_id: 99,
                    client_key: 99,
                    user: 8,
                    contract: 1,
                    side: OrderSide::Buy,
                    price,
                    volume,
                    margin_mode: MarginMode::Standard,
                    requested_leverage: 0,
                    expected_risk_epoch: 0,
                    max_initial_margin: Fixed::ZERO,
                    reduce_only: false,
                    hold_id: 99,
                    now_ms: 1_000,
                    engine_order,
                })
                .outcome,
            OptionOutcome::Intent { .. }
        ));

        // A still-active contract is only claimable through its configured target.
        assert!(
            state.claimable_outbox(77, 1_000, 10, &[2]).is_empty(),
            "an active contract must not be claimed for a removed target"
        );

        // Once the contract is past last trade (or halted), a dispatcher can
        // claim its records even though its target is no longer configured.
        let claimed = state.claimable_outbox(77, 1_500, 10, &[2]);
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].order_id, 99);

        let seq = state.seq();
        let claimed = state.claim_outbox(77, 1_500, 5_000, 10, &[2], seq);
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].order_id, 99);
        assert!(state.outbox_lease(99, OutboxKind::Submit).is_some());

        // Renewal preview sees the owner's lease, but the idle wait preview
        // treats active leases as exclusive until expiry.
        assert_eq!(state.claimable_outbox(77, 1_600, 10, &[2]).len(), 1);
        assert!(
            state
                .claimable_outbox_for_wait(77, 1_600, 10, &[2])
                .is_empty()
        );
        assert_eq!(
            state.claimable_outbox_for_wait(77, 6_500, 10, &[2]).len(),
            1
        );

        // The same worker can still see cleanup records when the contract is
        // halted even before its last-trade timestamp.
        assert!(matches!(
            state
                .apply(&OptionCommand::SetContractStatus {
                    contract: 1,
                    status: ContractStatus::ExpiryHalt,
                })
                .outcome,
            OptionOutcome::ContractStatus { .. }
        ));
        assert_eq!(state.claimable_outbox(77, 1_000, 10, &[2]).len(), 1);
    }

    #[test]
    fn history_pages_use_indexes_and_bounded_order() {
        let mut state = OptionState::default();
        for user in [3u64, 1, 2] {
            state.accounts.insert(
                AccountKey::user(user, 1),
                Buckets {
                    available: Fixed::from_units(user as i128),
                    held: Fixed::ZERO,
                },
            );
        }
        let accounts = state.accounts_page(2);
        assert_eq!(accounts.len(), 2);
        assert_eq!(accounts[0].account, AccountKey::user(1, 1));
        assert_eq!(accounts[1].account, AccountKey::user(2, 1));

        for (id, user, seq) in [(1u128, 7u64, 10u64), (2, 7, 20), (3, 8, 30)] {
            let mut order = intent(id, user, OrderSide::Buy);
            order.created_seq = seq;
            state.orders.insert(id, order);
        }
        state.rebuild_derived();
        let orders = state.orders_page(2);
        assert_eq!(
            orders.iter().map(|view| view.order.id).collect::<Vec<_>>(),
            vec![3, 2]
        );
        let user_orders = state.orders_for_user(7, false, 10);
        assert_eq!(
            user_orders
                .iter()
                .map(|view| view.order.id)
                .collect::<Vec<_>>(),
            vec![2, 1]
        );

        for (order_id, state_, seq) in [
            (1u128, OutboxState::Pending, 5u64),
            (2, OutboxState::Done, 1),
            (3, OutboxState::Pending, 3),
        ] {
            state.outbox.insert(
                (order_id, OutboxKind::Submit),
                OutboxRecord {
                    order_id,
                    kind: OutboxKind::Submit,
                    state: state_,
                    attempts: 0,
                    seq,
                },
            );
        }
        state
            .liquidation_decisions
            .insert(7, liquidation_record(7, 7, 10));
        state
            .liquidation_decisions
            .insert(8, liquidation_record(8, 7, 20));
        state
            .liquidation_decisions
            .insert(9, liquidation_record(9, 8, 30));
        state.settlement_records.insert(
            (1, 7),
            OptionSettlement {
                contract: 1,
                user: 7,
                contracts: Fixed::from_units(1),
                settlement_price: Fixed::from_units(100),
                intrinsic: Fixed::ZERO,
                value: Fixed::ZERO,
                fee: Fixed::ZERO,
                shortfall: Fixed::ZERO,
                long: true,
                seq: 1,
            },
        );
        state.rebuild_derived();

        let pending = state.pending_outbox(10);
        assert_eq!(
            pending.iter().map(|record| record.seq).collect::<Vec<_>>(),
            vec![3, 5],
            "oldest-first and pending only"
        );
        let liquidations = state.liquidations_for_user(7, 10);
        assert_eq!(
            liquidations
                .iter()
                .map(|record| record.decision_id)
                .collect::<Vec<_>>(),
            vec![8, 7],
            "newest-first"
        );
        assert_eq!(state.settlements_for_user(7).len(), 1);
    }

    #[test]
    fn positions_page_resumes_after_the_cursor() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        for user in [3u64, 1, 2] {
            state.positions.insert((user, 1), position(user, 1, 0));
        }
        state.rebuild_derived();

        let first = state.positions_page(None, 2);
        assert_eq!(
            first
                .positions
                .iter()
                .map(|position| position.user)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(first.contracts.len(), 1);
        assert_eq!(first.contract(1).unwrap().contract_id, 1);
        let second = state.positions_page(Some((2, 1)), 2);
        assert_eq!(
            second
                .positions
                .iter()
                .map(|position| position.user)
                .collect::<Vec<_>>(),
            vec![3]
        );
    }

    #[test]
    fn position_pages_share_one_contract_spec_and_mark_per_contract() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        let mut second = fee_spec(usd, qqq);
        second.contract_id = 2;
        second.target = 2;
        second.strike = Fixed::from_units(600);
        state.contracts.insert(2, second);
        state.risk_checkpoints.insert(
            qqq,
            OptionRiskCheckpoint {
                underlying_id: qqq,
                underlying_price: Fixed::from_units(500),
                epoch: 1,
                ts_ms: 1_000,
                marks: vec![
                    OptionMark {
                        contract: 1,
                        mark: Fixed::from_units(100),
                        iv: Fixed::ZERO,
                        stress_im_per_contract: Fixed::from_units(10_000),
                        stress_mm_per_contract: Fixed::from_units(3_000),
                    },
                    OptionMark {
                        contract: 2,
                        mark: Fixed::from_units(120),
                        iv: Fixed::ZERO,
                        stress_im_per_contract: Fixed::from_units(12_000),
                        stress_mm_per_contract: Fixed::from_units(3_600),
                    },
                ],
            },
        );
        for (user, contract) in [(1, 1), (2, 1), (3, 2)] {
            let mut row = position(user, 1, 0);
            row.contract = contract;
            state.positions.insert((user, contract), row);
        }
        state.rebuild_derived();

        let page = state.positions_page(None, 10);
        assert_eq!(page.len(), 3);
        assert_eq!(page.contracts.len(), 2);
        assert_eq!(page.marks.len(), 2);
        assert_eq!(page.contract(1).unwrap().strike, Fixed::from_units(500));
        assert_eq!(page.contract(2).unwrap().strike, Fixed::from_units(600));
        assert_eq!(page.mark(1).unwrap().mark, Fixed::from_units(100));
        assert_eq!(page.mark(2).unwrap().mark, Fixed::from_units(120));
        let round_trip: OptionPositionPage =
            serde_json::from_value(serde_json::to_value(&page).unwrap()).unwrap();
        assert_eq!(round_trip, page);

        let contract_page = state.positions_by_contract(1, 0, 10);
        assert_eq!(contract_page.len(), 2);
        assert_eq!(contract_page.contracts.len(), 1);
        assert_eq!(contract_page.mark(1).unwrap().mark, Fixed::from_units(100));
        assert!(contract_page.positions.iter().all(|p| p.contract == 1));
    }

    #[test]
    fn targeted_outbox_page_merges_targets_in_sequence_order() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        let mut second = fee_spec(usd, qqq);
        second.contract_id = 2;
        second.target = 2;
        state.contracts.insert(2, second);

        for (order_id, contract, seq) in [(10u128, 1u32, 5u64), (20, 2, 1), (30, 1, 3)] {
            let mut order = intent(order_id, 7, OrderSide::Buy);
            order.contract = contract;
            state.orders.insert(order_id, order);
            state.outbox.insert(
                (order_id, OutboxKind::Submit),
                OutboxRecord {
                    order_id,
                    kind: OutboxKind::Submit,
                    state: OutboxState::Pending,
                    attempts: 0,
                    seq,
                },
            );
        }
        state.rebuild_derived();

        let page = state.claimable_outbox(1, 0, 2, &[1, 2]);
        assert_eq!(
            page.iter()
                .map(|record| record.order_id)
                .collect::<Vec<_>>(),
            vec![20, 30],
            "one merged, oldest-first page across both target indexes"
        );
        let limited = state.claimable_outbox(1, 0, 1, &[1, 2]);
        assert_eq!(
            limited
                .iter()
                .map(|record| record.order_id)
                .collect::<Vec<_>>(),
            vec![20],
            "the page limit stops the merge"
        );
    }

    #[test]
    fn positions_by_contract_pages_only_that_contract() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        let mut second = fee_spec(usd, qqq);
        second.contract_id = 2;
        state.contracts.insert(2, second);

        for (user, contract, size) in [(7, 1, 1), (8, 1, -1), (7, 2, 1)] {
            let mut row = position(user, size, 0);
            row.contract = contract;
            state.positions.insert((user, contract), row);
            state.user_positions.insert((user, contract));
            state.contract_positions.insert((contract, user));
        }
        state.rebuild_derived();

        let page = state.positions_by_contract(1, 0, 10);
        assert_eq!(
            page.positions
                .iter()
                .map(|position| (position.user, position.contract))
                .collect::<Vec<_>>(),
            vec![(7, 1), (8, 1)]
        );
        assert!(
            page.positions.iter().all(|position| position.contract == 1),
            "contract 2 must not leak into contract 1's risk page"
        );

        let from_eight = state.positions_by_contract(1, 8, 10);
        assert_eq!(
            from_eight
                .positions
                .iter()
                .map(|position| position.user)
                .collect::<Vec<_>>(),
            vec![8]
        );
        assert_eq!(
            state
                .positions_by_contract(2, 0, 10)
                .positions
                .iter()
                .map(|position| position.user)
                .collect::<Vec<_>>(),
            vec![7]
        );
        state.validate().unwrap();
    }

    #[test]
    fn contract_open_interest_tracks_partial_and_full_closes() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        state.positions.insert((7, 1), position(7, 5, 0));
        state.user_positions.insert((7, 1));
        state.contract_positions.insert((1, 7));
        state.rebuild_derived();

        let risk = state.contract_risk(1).expect("contract risk");
        assert_eq!(risk.open_interest, Fixed::from_units(5));
        assert_eq!(risk.positions, 1);

        state
            .apply_position_side(
                intent(10, 7, OrderSide::Sell),
                Fixed::from_units(120),
                Fixed::from_units(2),
                false,
                5,
            )
            .unwrap();
        let risk = state.contract_risk(1).expect("contract risk");
        assert_eq!(risk.open_interest, Fixed::from_units(3));
        assert_eq!(risk.positions, 1);

        state
            .apply_position_side(
                intent(11, 7, OrderSide::Sell),
                Fixed::from_units(120),
                Fixed::from_units(3),
                false,
                6,
            )
            .unwrap();
        assert!(state.position(7, 1).is_none());
        let risk = state.contract_risk(1).expect("contract risk");
        assert_eq!(risk.open_interest, Fixed::ZERO);
        assert_eq!(risk.positions, 0);
        assert_eq!(
            state
                .contract_risks()
                .iter()
                .find(|view| view.contract == 1)
                .map(|view| (view.open_interest, view.positions)),
            Some((Fixed::ZERO, 0))
        );
        state.validate().unwrap();
    }

    #[test]
    fn full_close_removes_the_long_and_the_short() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");

        // A long is closed by a sell: premium PnL is realized, no margin.
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        state.positions.insert((7, 1), position(7, 1, 0));
        state.user_positions.insert((7, 1));
        state.contract_positions.insert((1, 7));
        state.rebuild_derived();
        let sell = intent(10, 7, OrderSide::Sell);
        state
            .apply_position_side(sell, Fixed::from_units(120), Fixed::from_units(1), false, 5)
            .unwrap();
        assert!(state.position(7, 1).is_none());
        assert!(!state.user_positions.contains(&(7, 1)));
        assert!(state.positions_page(None, 10).is_empty());
        let risk = state.contract_risk(1).expect("contract risk");
        assert_eq!(risk.open_interest, Fixed::ZERO);
        assert_eq!(risk.positions, 0);

        // A short is covered by a buy: the margin claim returns to available
        // and the position row disappears.
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        state.positions.insert((8, 1), position(8, -1, 10_000));
        state.user_positions.insert((8, 1));
        state.contract_positions.insert((1, 8));
        state.rebuild_derived();
        state.accounts.insert(
            AccountKey::user(8, usd),
            Buckets {
                available: Fixed::ZERO,
                held: Fixed::from_units(10_000),
            },
        );
        let buy = intent(11, 8, OrderSide::Buy);
        state
            .apply_position_side(buy, Fixed::from_units(80), Fixed::from_units(1), true, 6)
            .unwrap();
        assert!(state.position(8, 1).is_none());
        assert_eq!(
            state.account_view(8, usd).available,
            Fixed::from_units(10_000)
        );
        assert_eq!(state.account_view(8, usd).held, Fixed::ZERO);
    }

    #[test]
    fn trim_terminal_on_load_drops_dead_positions_but_keeps_margin_dust() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        state.positions.insert((7, 1), position(7, 1, 0));
        state.user_positions.insert((7, 1));
        state.contract_positions.insert((1, 7));
        state.positions.insert((8, 1), position(8, -1, 500));
        state.user_positions.insert((8, 1));
        state.contract_positions.insert((1, 8));
        state.settlement_cursor.insert(1, 8);
        let mut closed = position(9, 0, 0);
        closed.state = OptionPositionState::Closed;
        state.positions.insert((9, 1), closed);
        state.user_positions.insert((9, 1));
        state.contract_positions.insert((1, 9));
        let mut dust = position(10, 0, 25);
        dust.state = OptionPositionState::Closed;
        state.positions.insert((10, 1), dust);
        state.user_positions.insert((10, 1));
        state.contract_positions.insert((1, 10));
        // A cursor for a contract with no live position is stale.
        state.settlement_cursor.insert(2, 9);
        state.trim_terminal_on_load();
        assert!(state.position(7, 1).is_some());
        assert!(state.position(8, 1).is_some());
        assert!(state.position(9, 1).is_none());
        assert_eq!(
            state.position(10, 1).map(|position| position.margin),
            Some(Fixed::from_units(25))
        );
        assert!(
            state.validate().is_err(),
            "residual margin must fail validate"
        );
        assert_eq!(state.settlement_cursor.len(), 1);
        assert!(state.settlement_cursor.contains_key(&1));
    }

    #[test]
    fn reschedule_contract_updates_non_terminal_session_and_keeps_state() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        let mut spec = fee_spec(usd, qqq);
        spec.expiry_ts = 2_000;
        spec.last_trade_ts = 2_000;
        spec.settlement_ts = 2_001;
        spec.status = ContractStatus::ExpiryHalt;
        state.contracts.insert(1, spec);
        state.positions.insert((7, 1), position(7, 1, 100));
        state.user_positions.insert((7, 1));
        state.contract_positions.insert((1, 7));
        state.rebuild_derived();

        let response = state.apply(&OptionCommand::RescheduleContract {
            contract: 1,
            expiry_ts: 4_000,
            last_trade_ts: 4_000,
            settlement_ts: 4_001,
        });
        assert!(matches!(
            response.outcome,
            OptionOutcome::ContractRescheduled {
                contract: 1,
                expiry_ts: 4_000,
                last_trade_ts: 4_000,
                settlement_ts: 4_001,
            }
        ));
        let updated = state.contract(1).unwrap();
        assert_eq!(updated.expiry_ts, 4_000);
        assert_eq!(updated.last_trade_ts, 4_000);
        assert_eq!(updated.settlement_ts, 4_001);
        assert_eq!(updated.status, ContractStatus::ExpiryHalt);
        assert_eq!(state.position(7, 1).unwrap().size, Fixed::from_units(1));

        // Invalid ordering is rejected without changing the stored schedule.
        let rejected = state.apply(&OptionCommand::RescheduleContract {
            contract: 1,
            expiry_ts: 3_000,
            last_trade_ts: 4_000,
            settlement_ts: 4_001,
        });
        assert!(matches!(
            rejected.outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::InvalidContract
            }
        ));
        assert_eq!(state.contract(1).unwrap().expiry_ts, 4_000);

        // A settled/terminal contract cannot be rescheduled.
        state.contracts.get_mut(&1).unwrap().status = ContractStatus::Settled;
        state.settlements.insert(
            1,
            ExpirySettlement {
                contract: 1,
                epoch: 1,
                settlement_price: Fixed::from_units(100),
                settlement_ts: 4_001,
                evidence: "test".to_string(),
                created_seq: 1,
            },
        );
        let closed = state.apply(&OptionCommand::RescheduleContract {
            contract: 1,
            expiry_ts: 6_000,
            last_trade_ts: 6_000,
            settlement_ts: 6_001,
        });
        assert!(matches!(
            closed.outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::ContractClosed
            }
        ));
        assert_eq!(state.contract(1).unwrap().expiry_ts, 4_000);
    }

    #[test]
    fn delist_requires_settlement_and_clears_target_state() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        state.target_status.insert(
            1,
            TargetStatus {
                target: 1,
                close_only: true,
                reason: "expiry".to_string(),
                updated_seq: 1,
            },
        );
        state.engine_cursors.insert(
            (1, 1),
            EventId {
                log_index: 10,
                ordinal: 0,
            },
        );

        // Delisting a trading contract is refused.
        assert_eq!(
            state
                .apply(&OptionCommand::SetContractStatus {
                    contract: 1,
                    status: ContractStatus::Delisted,
                })
                .outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::InvalidOrder
            }
        );

        // Settling without a replicated settlement record is refused too.
        assert_eq!(
            state
                .apply(&OptionCommand::SetContractStatus {
                    contract: 1,
                    status: ContractStatus::Settled,
                })
                .outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::InvalidOrder
            }
        );

        state.settlements.insert(
            1,
            ExpirySettlement {
                contract: 1,
                epoch: 1,
                settlement_price: Fixed::from_units(600),
                settlement_ts: 1_800_000_100_000,
                evidence: "settled".to_string(),
                created_seq: 1,
            },
        );
        // A settlement record alone is not enough while a position is open.
        state.contracts.get_mut(&1).unwrap().status = ContractStatus::Settling;
        state.positions.insert((7, 1), position(7, 1, 0));
        state.user_positions.insert((7, 1));
        state.contract_positions.insert((1, 7));
        state.rebuild_derived();
        assert_eq!(
            state
                .apply(&OptionCommand::SetContractStatus {
                    contract: 1,
                    status: ContractStatus::Settled,
                })
                .outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::InvalidOrder
            }
        );

        state.positions.clear();
        state.user_positions.clear();
        state.contract_positions.clear();
        state.contract_open.clear();
        // A live order also blocks settlement.
        let live = intent(13, 7, OrderSide::Buy);
        state.orders.insert(13, live);
        state.index_new_order(&live);
        assert_eq!(
            state
                .apply(&OptionCommand::SetContractStatus {
                    contract: 1,
                    status: ContractStatus::Settled,
                })
                .outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::InvalidOrder
            }
        );
        state.orders.remove(&13);
        state.remove_order_indexes(&live);
        assert!(matches!(
            state
                .apply(&OptionCommand::SetContractStatus {
                    contract: 1,
                    status: ContractStatus::Settled,
                })
                .outcome,
            OptionOutcome::ContractStatus {
                status: ContractStatus::Settled,
                ..
            }
        ));
        // The same order blocks the tombstone.
        let live = intent(12, 7, OrderSide::Buy);
        state.orders.insert(12, live);
        state.index_new_order(&live);
        assert_eq!(
            state
                .apply(&OptionCommand::SetContractStatus {
                    contract: 1,
                    status: ContractStatus::Delisted,
                })
                .outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::InvalidOrder
            }
        );
        state.orders.remove(&12);
        state.remove_order_indexes(&live);

        state.engine_cursors.insert(
            (1, 1),
            EventId {
                log_index: 10,
                ordinal: 0,
            },
        );
        state.settlement_cursor.insert(1, 7);
        state
            .reduce_reserved
            .insert((7, 1, OrderSide::Buy), Fixed::from_units(1));
        assert!(matches!(
            state
                .apply(&OptionCommand::SetContractStatus {
                    contract: 1,
                    status: ContractStatus::Delisted,
                })
                .outcome,
            OptionOutcome::ContractStatus {
                status: ContractStatus::Delisted,
                ..
            }
        ));
        assert!(state.target_status.is_empty());
        assert!(state.settlement_cursor.is_empty());
        assert!(state.reduce_reserved.is_empty());
        // The ingestor may still be draining; the cursor is removed with the
        // terminal contract, not at delist.
        assert_eq!(state.engine_cursors.len(), 1);
        state.validate().unwrap();
    }

    #[test]
    fn rejected_event_does_not_terminate_the_resting_order() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        let mut resting = intent(12, 7, OrderSide::Buy);
        resting.engine_sequence = Some(9);
        state.orders.insert(12, resting);
        state.index_new_order(&resting);
        state.sequence_orders.insert((1, 9), 12);
        let response = state.apply(&OptionCommand::ApplyOptionEvents {
            target: 1,
            engine_id: 1,
            events: std::sync::Arc::new(vec![OptionEvent {
                event_id: EventId {
                    log_index: 7,
                    ordinal: 0,
                },
                kind: OptionEventKind::Rejected,
                order_sequence: 9,
                counterparty_sequence: None,
                previous_sequence: None,
                side: OrderSide::Buy,
                price: resting.price,
                volume: resting.volume,
                notional: Fixed::ZERO,
                taker_fee: Fixed::ZERO,
                maker_fee: Fixed::ZERO,
            }]),
        });
        assert!(matches!(
            response.outcome,
            OptionOutcome::Ingested {
                applied: 0,
                skipped: 1,
                ..
            }
        ));
        let order = state.orders.get(&12).unwrap();
        assert_eq!(order.state, OrderState::Open);
        assert_eq!(order.engine_sequence, Some(9));
        assert!(
            state
                .orders_for_user(7, true, 10)
                .iter()
                .any(|view| view.order.id == 12)
        );
        // A rejected event for an unbound placement sequence is skipped too.
        let response = state.apply(&OptionCommand::ApplyOptionEvents {
            target: 1,
            engine_id: 1,
            events: std::sync::Arc::new(vec![OptionEvent {
                event_id: EventId {
                    log_index: 8,
                    ordinal: 0,
                },
                kind: OptionEventKind::Rejected,
                order_sequence: 77,
                counterparty_sequence: None,
                previous_sequence: None,
                side: OrderSide::Buy,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(1),
                notional: Fixed::ZERO,
                taker_fee: Fixed::ZERO,
                maker_fee: Fixed::ZERO,
            }]),
        });
        assert!(matches!(
            response.outcome,
            OptionOutcome::Ingested {
                applied: 0,
                skipped: 1,
                ..
            }
        ));
    }

    #[test]
    fn admin_close_expires_orders_settles_positions_and_releases_frozen_funds() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        let mut spec = fee_spec(usd, qqq);
        spec.taker_fee_rate = Fixed::ZERO;
        state.contracts.insert(1, spec);
        state.risk_policies.insert(qqq, fee_policy(qqq));
        state.risk_checkpoints.insert(
            qqq,
            OptionRiskCheckpoint {
                underlying_id: qqq,
                underlying_price: Fixed::from_units(600),
                epoch: 1,
                ts_ms: 1_000,
                marks: vec![OptionMark {
                    contract: 1,
                    mark: Fixed::from_units(50),
                    iv: Fixed::ZERO,
                    stress_im_per_contract: Fixed::from_units(5_000),
                    stress_mm_per_contract: Fixed::from_units(3_000),
                }],
            },
        );
        for (user, transfer) in [(7u64, 1u128), (8, 2)] {
            assert!(matches!(
                state
                    .apply(&OptionCommand::CreditCollateral {
                        transfer_id: transfer,
                        user,
                        asset: usd,
                        amount: Fixed::from_units(100_000),
                    })
                    .outcome,
                OptionOutcome::Applied { .. }
            ));
        }
        let now = Fixed::from_units(100);
        let volume = Fixed::from_units(1);
        for (order_id, user, side, hold_id) in [
            (10u128, 7u64, OrderSide::Buy, 110u128),
            (20, 8, OrderSide::Sell, 120),
            (30, 7, OrderSide::Buy, 130),
        ] {
            assert!(matches!(
                state
                    .apply(&OptionCommand::PlaceOptionIntent {
                        order_id,
                        client_key: order_id,
                        user,
                        contract: 1,
                        side,
                        price: now,
                        volume,
                        margin_mode: MarginMode::Standard,
                        requested_leverage: 5,
                        expected_risk_epoch: 0,
                        max_initial_margin: Fixed::ZERO,
                        reduce_only: false,
                        hold_id,
                        now_ms: 1_000,
                        engine_order: option_engine_order(side, 100, 1),
                    })
                    .outcome,
                OptionOutcome::Intent { .. }
            ));
            assert!(
                state
                    .apply(&OptionCommand::BindOptionOrder {
                        order_id,
                        engine_id: 1,
                        engine_sequence: match order_id {
                            10 => 1,
                            20 => 2,
                            _ => 3,
                        },
                    })
                    .is_ok()
            );
        }
        // Fill the crossing orders to open one long (7) and one short (8),
        // leaving order 30 open with its premium hold frozen.
        let filled = state.apply(&OptionCommand::ApplyOptionEvents {
            target: 1,
            engine_id: 1,
            events: std::sync::Arc::new(vec![option_fill(1, 1, Some(2), OrderSide::Buy, 100, 1)]),
        });
        assert!(matches!(
            filled.outcome,
            OptionOutcome::Ingested { applied: 1, .. }
        ));
        assert_eq!(
            state.position(7, 1).map(|position| position.size),
            Some(Fixed::from_units(1))
        );
        assert_eq!(
            state.position(8, 1).map(|position| position.size),
            Some(Fixed::from_units(-1))
        );
        assert!(state.held(7, usd) > Fixed::ZERO);
        assert!(state.held(8, usd) > Fixed::ZERO);
        assert_eq!(state.orders_for_user(7, true, 10).len(), 1);
        assert!(!state.holds.is_empty());

        let response = state.apply(&OptionCommand::AdminCloseContract {
            contract: 1,
            settlement_price: Fixed::from_units(600),
            now_ms: 1_000,
            reason: "weekly rotation".to_string(),
        });
        assert!(
            matches!(
                response.outcome,
                OptionOutcome::AdminClosed {
                    contract: 1,
                    orders_expired: 1,
                    positions_settled: 2,
                    settlement_price,
                    status: ContractStatus::Delisted,
                    already_closed: false,
                    ..
                } if settlement_price == Fixed::from_units(600)
            ),
            "{:?}",
            response.outcome
        );
        assert_eq!(
            state.contract(1).map(|contract| contract.status),
            Some(ContractStatus::Delisted)
        );
        assert!(state.position(7, 1).is_none());
        assert!(state.position(8, 1).is_none());
        assert!(state.holds.is_empty());
        assert_eq!(state.held(7, usd), Fixed::ZERO);
        assert_eq!(state.held(8, usd), Fixed::ZERO);
        assert!(!state.has_open_orders(1));
        assert!(state.orders_for_user(7, true, 10).is_empty());
        assert_eq!(state.outbox_pending.len(), 0);
        assert_eq!(
            state.orders.get(&30).map(|order| order.state),
            Some(OrderState::Expired)
        );
        let settlement = state.settlement(1).expect("admin settlement record");
        assert_eq!(settlement.settlement_price, Fixed::from_units(600));
        assert_eq!(settlement.settlement_ts, 1_000);
        let long = state.settlement_record(1, 7).expect("long settlement");
        assert!(long.long);
        assert_eq!(long.value, Fixed::from_units(10_000));
        let short = state.settlement_record(1, 8).expect("short settlement");
        assert!(!short.long);
        assert_eq!(short.value, Fixed::from_units(10_000));
        state.validate().unwrap();

        // Repeating the admin close is an idempotent no-op.
        let replay = state.apply(&OptionCommand::AdminCloseContract {
            contract: 1,
            settlement_price: Fixed::from_units(600),
            now_ms: 1_000,
            reason: "weekly rotation".to_string(),
        });
        assert!(matches!(
            replay.outcome,
            OptionOutcome::AdminClosed {
                orders_expired: 0,
                positions_settled: 0,
                already_closed: true,
                ..
            }
        ));
        state.validate().unwrap();
    }

    #[test]
    fn admin_close_without_price_requires_fresh_checkpoint() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        let missing = state.apply(&OptionCommand::AdminCloseContract {
            contract: 1,
            settlement_price: Fixed::ZERO,
            now_ms: 1_000,
            reason: "rotation".to_string(),
        });
        assert!(matches!(
            missing.outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::RiskCheckpointMissing
            }
        ));
        state.risk_policies.insert(qqq, fee_policy(qqq));
        state.risk_checkpoints.insert(
            qqq,
            OptionRiskCheckpoint {
                underlying_id: qqq,
                underlying_price: Fixed::from_units(600),
                epoch: 1,
                ts_ms: 1_000,
                marks: Vec::new(),
            },
        );
        let stale = state.apply(&OptionCommand::AdminCloseContract {
            contract: 1,
            settlement_price: Fixed::ZERO,
            now_ms: 10_000,
            reason: "rotation".to_string(),
        });
        assert!(matches!(
            stale.outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::StaleRisk
            }
        ));
        let closed = state.apply(&OptionCommand::AdminCloseContract {
            contract: 1,
            settlement_price: Fixed::ZERO,
            now_ms: 1_000,
            reason: "rotation".to_string(),
        });
        assert!(matches!(
            closed.outcome,
            OptionOutcome::AdminClosed {
                settlement_price,
                ..
            } if settlement_price == Fixed::from_units(600)
        ));
        state.validate().unwrap();
    }

    #[test]
    fn a_late_fill_cannot_reopen_a_settled_contract() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        let mut contract = fee_spec(usd, qqq);
        contract.status = ContractStatus::Settled;
        state.contracts.insert(1, contract);
        state.settlements.insert(
            1,
            ExpirySettlement {
                contract: 1,
                epoch: 1,
                settlement_price: Fixed::from_units(600),
                settlement_ts: 1_800_000_100_000,
                evidence: "settled".to_string(),
                created_seq: 1,
            },
        );
        let mut order = intent(12, 7, OrderSide::Buy);
        order.engine_sequence = Some(9);
        state.orders.insert(12, order);
        state.user_orders.entry(7).or_default().insert((1, 12));
        state.sequence_orders.insert((1, 9), 12);
        state.accounts.insert(
            AccountKey::user(7, usd),
            Buckets {
                available: Fixed::from_units(100_000),
                held: Fixed::ZERO,
            },
        );
        let before = state.account_view(7, usd);
        let response = state.apply(&OptionCommand::ApplyOptionEvents {
            target: 1,
            engine_id: 1,
            events: std::sync::Arc::new(vec![OptionEvent {
                event_id: EventId {
                    log_index: 1,
                    ordinal: 0,
                },
                kind: OptionEventKind::Fill,
                order_sequence: 9,
                counterparty_sequence: None,
                previous_sequence: None,
                side: OrderSide::Buy,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(1),
                notional: Fixed::from_units(100),
                taker_fee: Fixed::ZERO,
                maker_fee: Fixed::ZERO,
            }]),
        });
        assert!(matches!(
            response.outcome,
            OptionOutcome::Ingested {
                applied: 0,
                skipped: 1,
                ..
            }
        ));
        assert!(state.position(7, 1).is_none());
        let after = state.account_view(7, usd);
        assert_eq!(after.available, before.available);
        assert_eq!(after.held, before.held);

        // The same guard holds after the tombstone. The simulated late
        // fill's order is terminal, so it does not block the tombstone.
        if let Some(order) = state.orders.get_mut(&12) {
            order.state = OrderState::Filled;
        }
        assert!(matches!(
            state
                .apply(&OptionCommand::SetContractStatus {
                    contract: 1,
                    status: ContractStatus::Delisted,
                })
                .outcome,
            OptionOutcome::ContractStatus {
                status: ContractStatus::Delisted,
                ..
            }
        ));
        let response = state.apply(&OptionCommand::ApplyOptionEvents {
            target: 1,
            engine_id: 1,
            events: std::sync::Arc::new(vec![OptionEvent {
                event_id: EventId {
                    log_index: 2,
                    ordinal: 0,
                },
                kind: OptionEventKind::Fill,
                order_sequence: 9,
                counterparty_sequence: None,
                previous_sequence: None,
                side: OrderSide::Buy,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(1),
                notional: Fixed::from_units(100),
                taker_fee: Fixed::ZERO,
                maker_fee: Fixed::ZERO,
            }]),
        });
        assert!(matches!(
            response.outcome,
            OptionOutcome::Ingested {
                applied: 0,
                skipped: 1,
                ..
            }
        ));
        assert!(state.position(7, 1).is_none());
    }

    #[test]
    fn target_status_for_an_unknown_target_is_ignored() {
        let mut state = OptionState::default();
        let response = state.apply(&OptionCommand::SetTargetStatus {
            target: 99,
            close_only: true,
            reason: "late gate".to_string(),
        });
        assert!(matches!(
            response.outcome,
            OptionOutcome::TargetStatus {
                target: 99,
                close_only: true
            }
        ));
        assert!(state.target_status.is_empty());

        state
            .contracts
            .insert(1, fee_spec(asset_id("USD"), asset_id("QQQ")));
        state.apply(&OptionCommand::SetTargetStatus {
            target: 1,
            close_only: true,
            reason: "expiry".to_string(),
        });
        assert!(state.target_status.contains_key(&1));

        // After the tombstone, a stale worker cannot recreate the gate.
        state.contracts.get_mut(&1).unwrap().status = ContractStatus::Settled;
        state.settlements.insert(
            1,
            ExpirySettlement {
                contract: 1,
                epoch: 1,
                settlement_price: Fixed::from_units(600),
                settlement_ts: 1_800_000_100_000,
                evidence: "settled".to_string(),
                created_seq: 1,
            },
        );
        assert!(matches!(
            state
                .apply(&OptionCommand::SetContractStatus {
                    contract: 1,
                    status: ContractStatus::Delisted,
                })
                .outcome,
            OptionOutcome::ContractStatus {
                status: ContractStatus::Delisted,
                ..
            }
        ));
        assert!(state.target_status.is_empty());
        state.apply(&OptionCommand::SetTargetStatus {
            target: 1,
            close_only: true,
            reason: "late gate".to_string(),
        });
        assert!(
            state.target_status.is_empty(),
            "a delisted target must not regain a gate"
        );
    }

    #[test]
    fn reduce_only_fill_never_opens_the_opposite_side() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        // The position was already closed by a non-reduce-only order; the
        // stale reduce-only sell now fills on the engine.
        let mut sell = intent(10, 7, OrderSide::Sell);
        sell.reduce_only = true;
        let applied = state
            .apply_position_side(sell, Fixed::from_units(120), Fixed::from_units(1), false, 5)
            .unwrap()
            .0;
        assert_eq!(applied, Fixed::ZERO);
        assert!(state.position(7, 1).is_none());
        assert_eq!(state.stats().reduce_only_excess_fills, 1);

        // A reduce-only fill larger than the remaining position closes it and
        // drops the excess instead of opening a short.
        state.positions.insert((8, 1), position(8, 1, 0));
        state.user_positions.insert((8, 1));
        state.contract_positions.insert((1, 8));
        state.rebuild_derived();
        let mut sell = intent(11, 8, OrderSide::Sell);
        sell.reduce_only = true;
        let applied = state
            .apply_position_side(sell, Fixed::from_units(120), Fixed::from_units(2), false, 6)
            .unwrap()
            .0;
        assert_eq!(applied, Fixed::from_units(1));
        assert!(state.position(8, 1).is_none());
        assert_eq!(state.stats().reduce_only_excess_fills, 2);
        state.validate().unwrap();
    }

    #[test]
    fn risk_checkpoint_ignores_unknown_and_terminal_marks() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        let mut terminal = fee_spec(usd, qqq);
        terminal.contract_id = 2;
        terminal.target = 2;
        terminal.status = ContractStatus::Delisted;
        state.contracts.insert(2, terminal);
        let mark = |contract| OptionMark {
            contract,
            mark: Fixed::from_units(2_000),
            iv: Fixed::from_units(2) / Fixed::from_units(10),
            stress_im_per_contract: Fixed::from_units(4_000_000),
            stress_mm_per_contract: Fixed::from_units(3_000_000),
        };
        let response = state.apply(&OptionCommand::SetRiskCheckpoint {
            checkpoint: OptionRiskCheckpoint {
                underlying_id: qqq,
                underlying_price: Fixed::from_units(500),
                epoch: 1,
                ts_ms: 1_000,
                marks: vec![mark(1), mark(2), mark(99)],
            },
        });
        assert!(matches!(
            response.outcome,
            OptionOutcome::RiskCheckpoint { contracts: 1, .. }
        ));
        assert_eq!(state.stats().ignored_marks, 2);
        let stored = state.risk_checkpoints.get(&qqq).unwrap();
        assert_eq!(stored.marks.len(), 1);
        assert_eq!(stored.marks[0].contract, 1);
        state.validate().unwrap();
    }

    #[test]
    fn terminal_caps_prune_contracts_and_history_deterministically() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        for id in 1..=4u32 {
            let mut spec = fee_spec(usd, qqq);
            spec.contract_id = id;
            spec.target = u64::from(id);
            spec.expiry_ts = 1_000 + u64::from(id);
            spec.status = if id == 4 {
                ContractStatus::Trading
            } else {
                ContractStatus::Delisted
            };
            state.contracts.insert(id, spec);
            if id < 4 {
                state.settlements.insert(
                    id,
                    ExpirySettlement {
                        contract: id,
                        epoch: 1,
                        settlement_price: Fixed::from_units(600),
                        settlement_ts: 2_000 + u64::from(id),
                        evidence: "settled".to_string(),
                        created_seq: 1,
                    },
                );
                state.settlement_records.insert(
                    (id, 7),
                    OptionSettlement {
                        contract: id,
                        user: 7,
                        contracts: Fixed::from_units(1),
                        settlement_price: Fixed::from_units(600),
                        intrinsic: Fixed::from_units(10),
                        value: Fixed::from_units(1_000),
                        fee: Fixed::ZERO,
                        shortfall: Fixed::ZERO,
                        long: true,
                        seq: 1,
                    },
                );
                state.margin_decisions.insert(
                    u128::from(id),
                    MarginAdjustment {
                        decision_id: u128::from(id),
                        user: 7,
                        contract: id,
                        target_margin: Fixed::from_units(1),
                        risk_epoch: 1,
                        seq: 1,
                    },
                );
            }
        }
        state.rebuild_derived();
        state.trim_contracts_to(2);
        // The two oldest terminal contracts are pruned; the newest terminal
        // contract and the live contract are kept.
        assert_eq!(state.contracts.len(), 2);
        assert!(!state.contracts.contains_key(&1));
        assert!(!state.contracts.contains_key(&2));
        assert!(state.contracts.contains_key(&3));
        assert!(state.contracts.contains_key(&4));
        assert!(!state.settlements.contains_key(&1));
        assert!(!state.settlements.contains_key(&2));
        assert!(state.settlements.contains_key(&3));
        assert!(state.settlement_records.keys().all(|(id, _)| *id == 3));
        assert!(!state.margin_decisions.contains_key(&1));
        assert!(!state.margin_decisions.contains_key(&2));
        assert!(state.margin_decisions.contains_key(&3));
        assert!(!state.margin_by_contract.contains_key(&1));
        assert!(!state.margin_by_contract.contains_key(&2));

        // History caps keep the smallest keys and prune the oldest records.
        state.trim_settlement_records_to(1);
        assert_eq!(state.settlement_records.len(), 1);
        assert_eq!(
            state.settlement_records.keys().next().copied(),
            Some((3, 7))
        );
        state.trim_decisions_to(0, 0);
        assert!(state.margin_decisions.is_empty());
        assert!(state.margin_by_contract.is_empty());
        state.transfers.insert(
            1,
            TransferRecord {
                user: 7,
                asset: usd,
                amount: Fixed::from_units(1),
                credit: true,
            },
        );
        state.transfers.insert(
            2,
            TransferRecord {
                user: 7,
                asset: usd,
                amount: Fixed::from_units(1),
                credit: true,
            },
        );
        state.trim_transfers_to(1);
        assert_eq!(state.transfers.keys().next().copied(), Some(2));

        let archived = state.take_pruned_archive();
        assert!(archived.iter().any(
            |record| matches!(record, ArchiveRecord::Contract { spec } if spec.contract_id == 1)
        ));
        assert!(archived.iter().any(|record| matches!(
            record,
            ArchiveRecord::Settlement { settlement } if settlement.contract == 1
        )));
        assert!(archived.iter().any(|record| matches!(
            record,
            ArchiveRecord::SettlementRecord { record } if record.contract == 1
        )));
        assert!(archived.iter().any(|record| matches!(
            record,
            ArchiveRecord::MarginDecision { decision } if decision.contract == 1
        )));
        assert!(
            archived
                .iter()
                .any(|record| matches!(record, ArchiveRecord::Transfer { id: 1, .. }))
        );
        assert!(state.take_pruned_archive().is_empty());
    }

    #[test]
    fn a_thirty_day_rotation_stays_bounded_and_deterministic() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let run = || {
            let mut state = OptionState::default();
            for day in 0..30u64 {
                for strike in 0..9u64 {
                    for (right, bit) in [(OptionRight::Call, 0u64), (OptionRight::Put, 1u64)] {
                        let contract = (day as u32) * 1_000 + (strike as u32) * 2 + bit as u32 + 1;
                        let mut spec = fee_spec(usd, qqq);
                        spec.contract_id = contract;
                        spec.target = u64::from(contract);
                        spec.right = right;
                        spec.expiry_ts = 1_000 + day * 10;
                        spec.last_trade_ts = spec.expiry_ts;
                        spec.settlement_ts = spec.expiry_ts + 1;
                        state.apply(&OptionCommand::ConfigureContract { spec: spec.clone() });
                        for user in 0..100u64 {
                            let mut position = position(user, 1, 0);
                            position.contract = contract;
                            state.positions.insert((user, contract), position);
                            state.user_positions.insert((user, contract));
                            state.contract_positions.insert((contract, user));
                        }
                        state.rebuild_derived();
                        state.apply(&OptionCommand::SettleExpiryBatch {
                            contract,
                            epoch: 1,
                            settlement_price: Fixed::from_units(600),
                            settlement_ts: spec.settlement_ts,
                            evidence: "drill".to_string(),
                            max_positions: 0,
                        });
                        state.apply(&OptionCommand::SetContractStatus {
                            contract,
                            status: ContractStatus::Delisted,
                        });
                    }
                }
            }
            state
        };
        let first = run();
        let second = run();
        first.validate().unwrap();
        assert_eq!(first.stats().positions, 0);
        assert_eq!(first.stats().contracts, 540);
        assert_eq!(first.stats().settlements, 540);
        assert_eq!(first.stats().settlement_records, 54_000);
        assert_eq!(first.state_hash(), second.state_hash());
    }

    #[test]
    fn an_old_snapshot_trims_closed_positions_and_converges_the_hash() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut old = OptionState::default();
        old.contracts.insert(1, fee_spec(usd, qqq));
        old.seq = 7;
        let mut closed = position(9, 0, 0);
        closed.state = OptionPositionState::Closed;
        old.positions.insert((9, 1), closed);
        old.user_positions.insert((9, 1));
        old.contract_positions.insert((1, 9));
        old.rebuild_derived();
        old.settlement_cursor.insert(1, 9);

        let mut loaded = OptionState::from_canonical(old.canonical());
        assert!(loaded.position(9, 1).is_some());
        loaded.trim_terminal_on_load();
        assert!(loaded.position(9, 1).is_none());
        assert!(loaded.settlement_cursor.is_empty());

        let mut expected = OptionState::default();
        expected.contracts.insert(1, fee_spec(usd, qqq));
        expected.seq = 7;
        assert_eq!(loaded.state_hash(), expected.state_hash());
    }

    #[test]
    fn open_order_indexes_track_terminal_transitions_and_pruning() {
        let ids = |views: Vec<OrderView>| {
            views
                .into_iter()
                .map(|view| view.order.id)
                .collect::<Vec<_>>()
        };
        let mut state = OptionState::default();
        let mut open = intent(1, 7, OrderSide::Buy);
        open.created_seq = 10;
        let mut terminal = intent(2, 7, OrderSide::Buy);
        terminal.created_seq = 20;
        terminal.state = OrderState::Filled;
        let mut other = intent(3, 8, OrderSide::Buy);
        other.created_seq = 30;
        state.orders.insert(1, open);
        state.orders.insert(2, terminal);
        state.orders.insert(3, other);
        state.rebuild_derived();

        assert_eq!(ids(state.orders_for_user(7, true, 10)), vec![1]);
        assert_eq!(ids(state.orders_for_user(7, false, 10)), vec![2, 1]);
        let page1 = ids(state.orders_for_user_before(7, false, u64::MAX, 1));
        assert_eq!(page1, vec![2]);
        let page2 = ids(state.orders_for_user_before(7, false, 20, 10));
        assert_eq!(page2, vec![1]);
        assert!(state.orders_for_user_before(7, false, 10, 10).is_empty());
        assert_eq!(ids(state.orders_for_user_before(7, true, 20, 10)), vec![1]);
        assert_eq!(ids(state.orders_by_contract(1, true, 10)), vec![1, 3]);
        assert_eq!(ids(state.orders_by_contract(1, false, 10)), vec![1, 2, 3]);
        let views = state.order_views(&[3, 2, 99]);
        assert_eq!(views.len(), 3);
        assert_eq!(views[0].as_ref().unwrap().order.id, 3);
        assert_eq!(views[1].as_ref().unwrap().order.id, 2);
        assert!(views[2].is_none());

        state.terminate_order(1, OrderState::Filled, 12);
        assert!(state.orders_for_user(7, true, 10).is_empty());
        assert_eq!(ids(state.orders_by_contract(1, true, 10)), vec![3]);
        assert_eq!(ids(state.orders_for_user(7, false, 10)), vec![2, 1]);

        state.terminate_order(3, OrderState::Cancelled, 13);
        assert!(state.orders_by_contract(1, true, 10).is_empty());
        state.remove_order(2);
        assert_eq!(ids(state.orders_for_user(7, false, 10)), vec![1]);
        assert_eq!(ids(state.orders_by_contract(1, false, 10)), vec![1, 3]);

        let restored = OptionState::from_canonical(state.canonical());
        assert!(restored.orders_for_user(7, true, 10).is_empty());
        assert!(restored.orders_for_user(8, true, 10).is_empty());
        assert_eq!(ids(restored.orders_by_contract(1, false, 10)), vec![1, 3]);
    }

    #[test]
    fn amend_uses_placement_risk_gates_and_notional_semantics() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        let mut spec = fee_spec(usd, qqq);
        spec.strike = Fixed::from_units(600);
        spec.last_trade_ts = 20_000;
        state.contracts.insert(1, spec);
        let mut policy = fee_policy(qqq);
        policy.max_short_notional_per_account = Fixed::from_units(115_000);
        state.risk_policies.insert(qqq, policy);
        state.risk_checkpoints.insert(
            qqq,
            OptionRiskCheckpoint {
                underlying_id: qqq,
                underlying_price: Fixed::from_units(500),
                epoch: 1,
                ts_ms: 1_000,
                marks: vec![OptionMark {
                    contract: 1,
                    mark: Fixed::from_units(100),
                    iv: Fixed::ZERO,
                    stress_im_per_contract: Fixed::from_units(1_000),
                    stress_mm_per_contract: Fixed::from_units(800),
                }],
            },
        );
        state.positions.insert((7, 1), position(7, -1, 100_000));
        let mut sell = intent(1, 7, OrderSide::Sell);
        sell.price = Fixed::from_units(10);
        sell.volume = Fixed::from_units(1);
        state.orders.insert(1, sell);
        state.rebuild_derived();

        state.apply(&OptionCommand::SetTargetStatus {
            target: 1,
            close_only: true,
            reason: "test".to_string(),
        });
        let rejected = state.apply(&OptionCommand::AmendOptionIntent {
            order_id: 1,
            new_price: Fixed::from_units(10),
            new_volume: Fixed::from_units(1),
            now_ms: 1_000,
        });
        assert_eq!(
            rejected.outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::TargetClosed
            }
        );
        state.apply(&OptionCommand::SetTargetStatus {
            target: 1,
            close_only: false,
            reason: String::new(),
        });

        // Existing short notional uses max(S, K): both positions contribute
        // 60,000 each, exceeding the 115,000 cap.
        let rejected = state.apply(&OptionCommand::AmendOptionIntent {
            order_id: 1,
            new_price: Fixed::from_units(10),
            new_volume: Fixed::from_units(1),
            now_ms: 1_000,
        });
        assert_eq!(
            rejected.outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::PositionLimit
            }
        );
        assert!(
            state
                .orders
                .get(&1)
                .is_some_and(|order| order.pending_amend.is_none())
        );

        state
            .risk_policies
            .get_mut(&qqq)
            .unwrap()
            .max_short_notional_per_account = Fixed::ZERO;
        state
            .risk_policies
            .get_mut(&qqq)
            .unwrap()
            .max_open_interest_per_contract = Fixed::from_units(1);
        let rejected = state.apply(&OptionCommand::AmendOptionIntent {
            order_id: 1,
            new_price: Fixed::from_units(10),
            new_volume: Fixed::from_units(2),
            now_ms: 1_000,
        });
        assert_eq!(
            rejected.outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::PositionLimit
            }
        );
        state
            .risk_policies
            .get_mut(&qqq)
            .unwrap()
            .max_open_interest_per_contract = Fixed::ZERO;

        state.risk_checkpoints.get_mut(&qqq).unwrap().ts_ms = 1;
        let rejected = state.apply(&OptionCommand::AmendOptionIntent {
            order_id: 1,
            new_price: Fixed::from_units(10),
            new_volume: Fixed::from_units(1),
            now_ms: 10_000,
        });
        assert_eq!(
            rejected.outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::StaleRisk
            }
        );
        state.risk_checkpoints.remove(&qqq);
        let rejected = state.apply(&OptionCommand::AmendOptionIntent {
            order_id: 1,
            new_price: Fixed::from_units(10),
            new_volume: Fixed::from_units(1),
            now_ms: 10_000,
        });
        assert_eq!(
            rejected.outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::RiskCheckpointMissing
            }
        );
        state.risk_checkpoints.insert(
            qqq,
            OptionRiskCheckpoint {
                underlying_id: qqq,
                underlying_price: Fixed::from_units(500),
                epoch: 1,
                ts_ms: 10_000,
                marks: vec![OptionMark {
                    contract: 1,
                    mark: Fixed::from_units(100),
                    iv: Fixed::ZERO,
                    stress_im_per_contract: Fixed::from_units(1_000),
                    stress_mm_per_contract: Fixed::from_units(800),
                }],
            },
        );
        let policy = state.risk_policies.get_mut(&qqq).unwrap();
        policy.close_only_health = Fixed::from_units(2_000);
        policy.liquidation_health = Fixed::from_units(1);
        let rejected = state.apply(&OptionCommand::AmendOptionIntent {
            order_id: 1,
            new_price: Fixed::from_units(10),
            new_volume: Fixed::from_units(1),
            now_ms: 10_000,
        });
        assert_eq!(
            rejected.outcome,
            OptionOutcome::Rejected {
                code: OptionErrorCode::AccountCloseOnly
            }
        );
    }

    #[test]
    fn bridge_counters_and_liability_follow_incremental_state() {
        let usd = asset_id("USD");
        let mut state = OptionState::default();
        for (id, user, amount) in [(1u128, 7u64, 100i128), (2, 8, 50)] {
            state.apply(&OptionCommand::CreditCollateral {
                transfer_id: id,
                user,
                asset: usd,
                amount: Fixed::from_units(amount),
            });
        }
        assert_eq!(state.bridge_liability(usd), Fixed::from_units(150));
        state.apply(&OptionCommand::DebitCollateral {
            transfer_id: 3,
            user: 7,
            asset: usd,
            amount: Fixed::from_units(20),
        });
        assert_eq!(state.bridge_liability(usd), Fixed::from_units(130));

        for (id, user) in [(1u128, 7u64), (2, 8), (3, 7)] {
            assert!(matches!(
                state
                    .apply(&OptionCommand::BeginBridgeTransfer {
                        transfer_id: id,
                        user,
                        asset: usd,
                        amount: Fixed::from_units(10),
                        direction: BridgeDirection::Deposit,
                        now_ms: id as u64,
                    })
                    .outcome,
                OptionOutcome::BridgeTransfer { .. }
            ));
        }
        assert_eq!(state.bridge_stats().pending, 3);
        assert_eq!(state.stats().bridge_pending, 3);
        for (next, now) in [
            (BridgeState::SpotSourceApplied, 10),
            (BridgeState::SpotDestinationApplied, 11),
            (BridgeState::Complete, 12),
        ] {
            assert!(matches!(
                state
                    .apply(&OptionCommand::AdvanceBridgeTransfer {
                        transfer_id: 1,
                        to: next,
                        now_ms: now,
                    })
                    .outcome,
                OptionOutcome::BridgeTransfer { .. }
            ));
        }
        let stats = state.bridge_stats();
        assert_eq!((stats.pending, stats.complete, stats.failed), (2, 1, 0));
        assert_eq!(state.stats().bridge_complete, 1);

        let failed = state.apply(&OptionCommand::FailBridgeTransfer {
            transfer_id: 2,
            reason: "test".to_string(),
            now_ms: 20,
        });
        assert!(matches!(
            failed.outcome,
            OptionOutcome::BridgeTransfer { .. }
        ));
        let repeated = state.apply(&OptionCommand::FailBridgeTransfer {
            transfer_id: 2,
            reason: "again".to_string(),
            now_ms: 21,
        });
        assert!(matches!(
            repeated.outcome,
            OptionOutcome::BridgeTransfer { .. }
        ));
        assert_eq!(state.bridge_terminal.len(), 2);
        let stats = state.bridge_stats();
        assert_eq!((stats.pending, stats.complete, stats.failed), (1, 1, 1));
        assert_eq!(state.stats().bridge_failed, 1);
        assert_eq!(state.bridge_liability(usd), Fixed::from_units(130));
    }

    #[test]
    fn retention_caps_apply_at_exact_boundaries() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        for id in 1..=4u32 {
            let mut spec = fee_spec(usd, qqq);
            spec.contract_id = id;
            spec.target = u64::from(id);
            spec.expiry_ts = 1_000 + u64::from(id);
            spec.status = if id == 4 {
                ContractStatus::Trading
            } else {
                ContractStatus::Delisted
            };
            state.contracts.insert(id, spec);
        }
        state.rebuild_derived();
        state.trim_contracts_to(4);
        assert_eq!(state.contracts.len(), 4);
        state.trim_contracts_to(3);
        assert!(!state.contracts.contains_key(&1));
        assert!(state.contracts.contains_key(&2));
        state.trim_contracts_to(2);
        assert!(!state.contracts.contains_key(&2));
        assert!(state.contracts.contains_key(&3));
        assert!(state.contracts.contains_key(&4));

        for (contract, user) in [(10u32, 1u64), (10, 2), (11, 1)] {
            state.settlement_records.insert(
                (contract, user),
                OptionSettlement {
                    contract,
                    user,
                    contracts: Fixed::from_units(1),
                    settlement_price: Fixed::from_units(100),
                    intrinsic: Fixed::ZERO,
                    value: Fixed::ZERO,
                    fee: Fixed::ZERO,
                    shortfall: Fixed::ZERO,
                    long: true,
                    seq: 1,
                },
            );
        }
        state.rebuild_derived();
        state.trim_settlement_records_to(4);
        assert_eq!(state.settlement_records.len(), 3);
        state.trim_settlement_records_to(3);
        assert_eq!(state.settlement_records.len(), 3);
        state.trim_settlement_records_to(2);
        assert!(!state.settlement_records.contains_key(&(10, 1)));
        assert_eq!(state.settlement_records.len(), 2);
        state.trim_settlement_records_to(1);
        assert!(!state.settlement_records.contains_key(&(10, 2)));
        assert!(state.settlement_records.contains_key(&(11, 1)));
        assert!(
            state
                .settlements_by_user
                .get(&2)
                .is_none_or(|s| s.is_empty())
        );

        for (id, seq) in [(101u128, 1u64), (102, 2), (103, 3)] {
            let mut order = intent(id, 7, OrderSide::Buy);
            order.contract = 4;
            order.created_seq = seq;
            order.state = OrderState::Filled;
            state.orders.insert(id, order);
        }
        state.rebuild_derived();
        state.record_terminal_order_to(101, 2);
        state.record_terminal_order_to(102, 2);
        assert!(state.orders.contains_key(&101));
        state.record_terminal_order_to(103, 2);
        assert!(!state.orders.contains_key(&101));
        assert!(state.orders.contains_key(&102));
        assert!(state.orders.contains_key(&103));
        assert_eq!(state.terminal_orders.len(), 2);
        assert!(
            state
                .user_orders
                .get(&7)
                .is_some_and(|ids| { ids.iter().all(|(_, id)| *id != 101) })
        );
        assert!(
            state
                .contract_orders
                .get(&4)
                .is_some_and(|ids| { ids.iter().all(|(_, id)| *id != 101) })
        );
        let archive = state.take_pruned_archive();
        assert!(
            archive
                .iter()
                .any(|record| matches!(record, ArchiveRecord::Order { order } if order.id == 101))
        );
        assert!(archive.iter().any(|record| matches!(
            record,
            ArchiveRecord::Contract { spec } if spec.contract_id == 1
        )));
        assert!(archive.iter().any(|record| matches!(
            record,
            ArchiveRecord::SettlementRecord { record } if record.contract == 10
        )));
    }
}

#[cfg(test)]
mod randomized_tests {
    use super::*;
    use crate::types::ContractStatus;
    use crate::types::ExerciseStyle;
    use crate::types::MarginMode;
    use crate::types::OptionCommand;
    use crate::types::OptionContractSpec;
    use crate::types::OptionMark;
    use crate::types::OptionOutcome;
    use crate::types::OptionRight;
    use crate::types::OptionRiskCheckpoint;
    use crate::types::OptionRiskPolicy;
    use crate::types::SettlementStyle;
    use crate::types::asset_id;

    fn fee_spec(usd: AssetId, qqq: AssetId) -> OptionContractSpec {
        OptionContractSpec {
            contract_id: 1,
            target: 1,
            symbol_id: 1,
            underlying_id: qqq,
            contract_multiplier: Fixed::from_units(100),
            quote_asset: usd,
            settlement_asset: usd,
            premium_asset: usd,
            expiry_ts: 2_000,
            last_trade_ts: 1_500,
            settlement_ts: 3_000,
            strike: Fixed::from_units(500),
            right: OptionRight::Call,
            exercise_style: ExerciseStyle::European,
            settlement_style: SettlementStyle::Cash,
            price_tick: Fixed::from_units(1) / Fixed::from_units(100),
            qty_step: Fixed::from_units(1),
            min_order: Fixed::from_units(1),
            max_order: Fixed::from_units(1_000),
            max_position: Fixed::from_units(1_000),
            max_exercise: Fixed::from_units(1_000),
            status: ContractStatus::Trading,
            auto_exercise: true,
            price_band_bps: 500,
            max_leverage: 5,
            margin_tiers: Vec::new(),
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::from_units(1) / Fixed::from_units(100),
            exercise_fee_rate: Fixed::ZERO,
            settlement_fee_rate: Fixed::ZERO,
            insurance_pool: 1,
        }
    }

    fn option_engine_order(side: OrderSide, price: i128, volume: i128) -> Order {
        let mut order = Order::new(
            match side {
                OrderSide::Buy => matchengine_raft::order_book::OrderSide::Buy,
                OrderSide::Sell => matchengine_raft::order_book::OrderSide::Sell,
            },
            Fixed::from_units(price),
            Fixed::from_units(volume),
            0,
        );
        order.symbol_id = 1;
        order
    }

    fn option_fill(
        log_index: u64,
        order_sequence: u64,
        counterparty_sequence: Option<u64>,
        side: OrderSide,
        price: i128,
        volume: i128,
    ) -> OptionEvent {
        OptionEvent {
            event_id: EventId {
                log_index,
                ordinal: 0,
            },
            kind: OptionEventKind::Fill,
            order_sequence,
            counterparty_sequence,
            previous_sequence: None,
            side,
            price: Fixed::from_units(price),
            volume: Fixed::from_units(volume),
            notional: Fixed::from_units(price * volume),
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
        }
    }

    #[test]
    fn randomized_options_fills_and_cancels_preserve_conservation_invariants() {
        let usd = asset_id("USD");
        let qqq = asset_id("QQQ");
        let mut state = OptionState::default();
        state.contracts.insert(1, fee_spec(usd, qqq));
        state.risk_policies.insert(
            qqq,
            OptionRiskPolicy {
                underlying_id: qqq,
                max_leverage_standard: 5,
                max_leverage_market_maker: 8,
                im_floor_rate: Fixed::from_units(5) / Fixed::from_units(100),
                mm_floor_rate: Fixed::from_units(3) / Fixed::from_units(100),
                im_buffer: Fixed::from_units(1),
                mm_buffer: Fixed::from_units(1),
                max_short_notional_per_account: Fixed::ZERO,
                max_short_contracts_per_contract: Fixed::ZERO,
                max_open_interest_per_contract: Fixed::ZERO,
                close_only_health: Fixed::from_units(5) / Fixed::from_units(10),
                liquidation_health: Fixed::from_units(2) / Fixed::from_units(10),
                liquidation_penalty: Fixed::ZERO,
                max_risk_age_ms: 5_000,
            },
        );
        state.risk_checkpoints.insert(
            qqq,
            OptionRiskCheckpoint {
                underlying_id: qqq,
                underlying_price: Fixed::from_units(500),
                epoch: 1,
                ts_ms: 1_000,
                marks: vec![OptionMark {
                    contract: 1,
                    mark: Fixed::from_units(100),
                    iv: Fixed::ZERO,
                    stress_im_per_contract: Fixed::from_units(10_000),
                    stress_mm_per_contract: Fixed::from_units(3_000),
                }],
            },
        );
        for (user, transfer_id) in [(7u64, 1u128), (8u64, 2u128)] {
            assert!(matches!(
                state
                    .apply(&OptionCommand::CreditCollateral {
                        transfer_id,
                        user,
                        asset: usd,
                        amount: Fixed::from_units(10_000_000),
                    })
                    .outcome,
                OptionOutcome::Applied { .. }
            ));
        }

        let mut seed = 0x243f_6a88_85a3_08d3u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut orders: Vec<(u128, u64, OrderSide, i128, i128)> = Vec::new();
        let mut next_order = 1_000u128;
        let mut next_sequence = 1u64;
        let mut next_log = 1u64;
        let mut fills = 0usize;
        let mut cancels = 0usize;

        for step in 0..250 {
            let choice = next() % 10;
            if choice <= 3 {
                let order_id = next_order;
                next_order += 1;
                let user = if next() % 2 == 0 { 7 } else { 8 };
                let side = if next() % 2 == 0 {
                    OrderSide::Buy
                } else {
                    OrderSide::Sell
                };
                let price = 10 + i128::from(next() % 11);
                let volume = 1 + i128::from(next() % 3);
                let response = state.apply(&OptionCommand::PlaceOptionIntent {
                    order_id,
                    client_key: order_id,
                    user,
                    contract: 1,
                    side,
                    price: Fixed::from_units(price),
                    volume: Fixed::from_units(volume),
                    margin_mode: MarginMode::Standard,
                    requested_leverage: 5,
                    expected_risk_epoch: 1,
                    max_initial_margin: Fixed::ZERO,
                    reduce_only: false,
                    hold_id: order_id,
                    now_ms: 1_000,
                    engine_order: option_engine_order(side, price, volume),
                });
                if matches!(response.outcome, OptionOutcome::Intent { .. }) {
                    let bound = state.apply(&OptionCommand::BindOptionOrder {
                        order_id,
                        engine_id: 1,
                        engine_sequence: next_sequence,
                    });
                    assert!(bound.is_ok(), "step {step} bind failed: {bound:?}");
                    orders.push((order_id, next_sequence, side, price, volume));
                    next_sequence += 1;
                }
            } else if choice <= 8 {
                let open: Vec<_> = orders
                    .iter()
                    .filter(|(order_id, ..)| {
                        state.orders.get(order_id).is_some_and(|order| {
                            !order.state.is_terminal() && order.open_volume() > Fixed::ZERO
                        })
                    })
                    .copied()
                    .collect();
                if open.len() < 2 {
                    continue;
                }
                let taker = open[next() as usize % open.len()];
                let opposite: Vec<_> = open
                    .iter()
                    .filter(|(_, _, side, ..)| *side != taker.2)
                    .copied()
                    .collect();
                if opposite.is_empty() {
                    continue;
                }
                let maker = opposite[next() as usize % opposite.len()];
                let taker_open =
                    state.orders[&taker.0].open_volume().raw() / 1_000_000_000_000_000_000;
                let maker_open =
                    state.orders[&maker.0].open_volume().raw() / 1_000_000_000_000_000_000;
                let max_volume = taker_open.min(maker_open).max(1) as u64;
                let volume = 1 + next() % max_volume.min(3);
                let event = option_fill(
                    next_log,
                    taker.1,
                    Some(maker.1),
                    taker.2,
                    maker.3,
                    i128::from(volume),
                );
                let response = state.apply(&OptionCommand::ApplyOptionEvents {
                    target: 1,
                    engine_id: 1,
                    events: std::sync::Arc::new(vec![event]),
                });
                assert!(
                    matches!(response.outcome, OptionOutcome::Ingested { .. }),
                    "step {step} fill failed: {:?}",
                    response.outcome
                );
                next_log += 1;
                fills += 1;
            } else {
                let open: Vec<_> = orders
                    .iter()
                    .filter(|(order_id, ..)| {
                        state
                            .orders
                            .get(order_id)
                            .is_some_and(|order| !order.state.is_terminal())
                    })
                    .map(|(order_id, ..)| *order_id)
                    .collect();
                if let Some(order_id) = open.get(next() as usize % open.len().max(1)).copied() {
                    let response = state.apply(&OptionCommand::CancelOptionOrder { order_id });
                    if response.is_ok() {
                        cancels += 1;
                    }
                }
            }
            state.validate().unwrap_or_else(|error| {
                panic!("step {step} broke an options invariant: {error}");
            });
            if step % 25 == 0 {
                let restored = OptionState::from_canonical(state.canonical());
                assert_eq!(restored.state_hash(), state.state_hash());
                restored.validate().unwrap();
            }
        }
        assert!(!orders.is_empty());
        assert!(fills > 0);
        assert!(cancels > 0);
        let restored = OptionState::from_canonical(state.canonical());
        assert_eq!(restored.state_hash(), state.state_hash());
        restored.validate().unwrap();
    }
}
