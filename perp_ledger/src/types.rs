//! Replicated perpetual-ledger commands, state views and wire types.
//!
//! This is the perp ledger's own schema (wire/snapshot v4). It deliberately
//! shares the compact fixed-width style of the spot ledger: ids are integers,
//! prices/quantities are 18-scale `Fixed`, and the Raft/gRPC envelope uses
//! postcard.
//!
//! The implemented slice covers:
//! - instruments, margin tiers and funding notional;
//! - perp collateral accounts/holds (USDT, perp ledger only);
//! - idempotent bridge credit/debit by `transfer_id`;
//! - perp order intents and a submit/cancel/amend outbox;
//! - ordered engine events and the isolated margin/PnL lifecycle;
//! - a long/short per-instrument liquidation index and risk views;
//! - price-weighted funding state plus bounded funding sweeps;
//! - grouped insurance-pool registration;
//! - mark checkpoints (read/backstop only, not a tick stream).

use std::sync::Arc;

use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderType;
use serde::Deserialize;
use serde::Serialize;

pub type UserId = u64;
pub type AssetId = u32;
pub type InstrumentId = u32;
pub type TargetId = u64;
pub type OrderId = u128;
pub type ClientKey = u128;
pub type HoldId = u128;
pub type TransferId = u128;
pub type DecisionId = u128;
pub type FillKey = (TargetId, u64, u32);

/// Stable numeric id for an asset code. This mirrors the spot ledger so the
/// bridge can share ids before an explicit asset registry exists.
pub fn asset_id(code: &str) -> u32 {
    let hash = blake3::hash(code.as_bytes());
    u32::from_le_bytes(hash.as_bytes()[..4].try_into().expect("4-byte hash")).max(1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum OrderSide {
    Buy,
    Sell,
}

impl OrderSide {
    pub const fn sign(self) -> i128 {
        match self {
            Self::Buy => 1,
            Self::Sell => -1,
        }
    }

    pub const fn opposite(self) -> Self {
        match self {
            Self::Buy => Self::Sell,
            Self::Sell => Self::Buy,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderState {
    PendingSubmit,
    Open,
    PartiallyFilled,
    Filled,
    Cancelled,
    Rejected,
    Expired,
    Unknown,
}

impl OrderState {
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Filled | Self::Cancelled | Self::Rejected | Self::Expired | Self::Unknown
        )
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PendingSubmit => "pending_submit",
            Self::Open => "open",
            Self::PartiallyFilled => "partially_filled",
            Self::Filled => "filled",
            Self::Cancelled => "cancelled",
            Self::Rejected => "rejected",
            Self::Expired => "expired",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum OutboxKind {
    Submit,
    Cancel,
    Amend,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutboxState {
    Pending,
    Done,
    Dead,
}

impl OutboxState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Done => "done",
            Self::Dead => "dead",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PositionState {
    Open,
    Liquidating,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarginTier {
    pub max_notional: Fixed,
    pub max_leverage: u32,
    pub maintenance_margin_rate: Fixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FundingNotional {
    Mark,
    Index,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstrumentSpec {
    pub instrument_id: InstrumentId,
    /// Engine target that matches this instrument.
    pub target: TargetId,
    /// Engine symbol id for the target process.
    pub symbol_id: u32,
    pub base_asset: AssetId,
    pub quote_asset: AssetId,
    pub settlement_asset: AssetId,
    pub price_tick: Fixed,
    pub qty_step: Fixed,
    pub max_leverage: u32,
    pub margin_tiers: Vec<MarginTier>,
    pub funding_interval_ms: u64,
    pub funding_notional: FundingNotional,
    pub funding_rate_cap: Fixed,
    pub interest_rate: Fixed,
    pub liquidation_fee_rate: Fixed,
    pub maker_fee_rate: Fixed,
    pub taker_fee_rate: Fixed,
    pub max_position: Fixed,
    pub max_order: Fixed,
    pub price_band_bps: u32,
    pub insurance_pool: u32,
    pub max_mark_age_ms: u64,
    pub max_mark_deviation_bps: u32,
}

impl InstrumentSpec {
    /// Initial margin for `notional` at `leverage`, using the worst-case tier
    /// for the notional. Rounded up to the settlement precision by the caller
    /// when a tick size is configured.
    pub fn initial_margin(&self, notional: Fixed, leverage: u32) -> Option<Fixed> {
        if leverage == 0 || leverage > self.max_leverage {
            return None;
        }
        let tier_leverage = self
            .margin_tiers
            .iter()
            .filter(|tier| notional <= tier.max_notional)
            .map(|tier| tier.max_leverage)
            .min()
            .unwrap_or(self.max_leverage);
        let effective = leverage.min(tier_leverage).max(1);
        Some(notional / Fixed::from_units(effective as i128))
    }

    pub fn maintenance_margin_rate(&self, notional: Fixed) -> Fixed {
        self.margin_tiers
            .iter()
            .filter(|tier| notional <= tier.max_notional)
            .map(|tier| tier.maintenance_margin_rate)
            .max()
            .unwrap_or(Fixed::ZERO)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkPoint {
    pub index: Fixed,
    pub mark: Fixed,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FundingState {
    pub epoch: u64,
    /// Price-weighted cumulative index (quote per base).
    pub index: Fixed,
    pub interval_ms: u64,
    pub rate_cap: Fixed,
}

impl FundingState {
    pub const fn new(interval_ms: u64, rate_cap: Fixed) -> Self {
        Self {
            epoch: 0,
            index: Fixed::ZERO,
            interval_ms,
            rate_cap,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FundingSweep {
    pub instrument: InstrumentId,
    pub epoch: u64,
    pub index: Fixed,
    pub cursor: Option<UserId>,
    pub last_chunk: u64,
    pub settled: u32,
    pub done: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InsuranceFund {
    pub pool: u32,
    pub balance: Fixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstrumentRiskView {
    pub instrument: InstrumentId,
    pub mark: Option<MarkPoint>,
    pub funding: Option<FundingState>,
    pub insurance: Option<InsuranceFund>,
    pub open_interest: Fixed,
    pub positions: u64,
    pub seq: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PositionRisk {
    pub user: UserId,
    pub instrument: InstrumentId,
    pub size: Fixed,
    pub entry_price: Fixed,
    pub margin: Fixed,
    pub mark: Fixed,
    pub equity: Fixed,
    pub unrealized_pnl: Fixed,
    pub maintenance_margin: Fixed,
    pub health: Fixed,
    pub liquidation_price: Fixed,
    /// Higher means earlier in the ADL queue.
    pub adl_rank: Fixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub user: UserId,
    pub instrument: InstrumentId,
    /// Signed base quantity: positive long, negative short.
    pub size: Fixed,
    pub entry_price: Fixed,
    /// Isolated margin currently allocated to this position.
    pub margin: Fixed,
    pub realized_pnl: Fixed,
    /// Last price-weighted funding index applied (quote per base).
    pub funding_index: Fixed,
    pub liquidation_price: Fixed,
    pub state: PositionState,
    pub opened_seq: u64,
    pub updated_seq: u64,
}

impl Position {
    pub const fn empty(user: UserId, instrument: InstrumentId) -> Self {
        Self {
            user,
            instrument,
            size: Fixed::ZERO,
            entry_price: Fixed::ZERO,
            margin: Fixed::ZERO,
            realized_pnl: Fixed::ZERO,
            funding_index: Fixed::ZERO,
            liquidation_price: Fixed::ZERO,
            state: PositionState::Open,
            opened_seq: 0,
            updated_seq: 0,
        }
    }

    pub fn notional(&self, mark: Fixed) -> Fixed {
        mark * self.size.abs()
    }

    pub fn is_open(&self) -> bool {
        self.size != Fixed::ZERO && self.state != PositionState::Closed
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingAmend {
    pub new_price: Fixed,
    pub new_volume: Fixed,
    pub target_hold: Fixed,
    pub previous_price: Fixed,
    pub previous_volume: Fixed,
    pub previous_hold: Fixed,
    pub delta_hold: Fixed,
    pub release_pending: Fixed,
}

/// A mark-price take-profit or stop-loss condition. Last-trade triggers stay in
/// the engine as ordinary stop orders; this type is only the perp-layer
/// decision path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum TriggerKind {
    TakeProfit,
    StopLoss,
    /// A mark-price liquidation decision (#46f). The decision's
    /// `trigger_price` is the bankruptcy price and its order is a reduce-only
    /// market close.
    Liquidate,
    /// An ADL/socialized-loss clawback booked when the insurance pool cannot
    /// absorb a liquidation shortfall. `trigger_price` is the amount charged.
    Adl,
}

impl TriggerKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TakeProfit => "take_profit",
            Self::StopLoss => "stop_loss",
            Self::Liquidate => "liquidate",
            Self::Adl => "adl",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum TriggerSource {
    /// The perp trigger service watches the live mark and submits a
    /// `TriggerPerpConditional` decision.
    Mark,
    /// Last-trade triggering is an engine stop order and must use
    /// `PlacePerpIntent` with a stop payload, not this ledger path.
    Last,
}

impl TriggerSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mark => "mark",
            Self::Last => "last",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConditionalState {
    Pending,
    Triggered,
    Cancelled,
}

impl ConditionalState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Triggered => "triggered",
            Self::Cancelled => "cancelled",
        }
    }
}

/// JSON-safe view of a conditional order. Ledger IDs are 128-bit and can
/// exceed the JSON number range, so the read API renders them as strings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionalOrderView {
    pub id: String,
    pub client_key: String,
    pub user: UserId,
    pub instrument: InstrumentId,
    pub side: String,
    pub price: Fixed,
    pub volume: Fixed,
    pub leverage: u32,
    pub reduce_only: bool,
    pub trigger_kind: String,
    pub trigger_price: Fixed,
    pub trigger_source: String,
    /// Engine execution shape when the trigger crosses: `"limit"` or
    /// `"market"`. A market conditional carries `price` as its hold reference
    /// while the stored engine order has no price.
    pub order_type: String,
    pub state: String,
    pub decision_id: Option<String>,
    pub created_seq: u64,
    pub updated_seq: u64,
}

impl From<ConditionalOrder> for ConditionalOrderView {
    fn from(order: ConditionalOrder) -> Self {
        Self {
            id: order.id.to_string(),
            client_key: order.client_key.to_string(),
            user: order.user,
            instrument: order.instrument,
            side: match order.side {
                OrderSide::Buy => "buy".to_string(),
                OrderSide::Sell => "sell".to_string(),
            },
            price: order.price,
            volume: order.volume,
            leverage: order.leverage,
            reduce_only: order.reduce_only,
            trigger_kind: order.trigger_kind.as_str().to_string(),
            trigger_price: order.trigger_price,
            trigger_source: order.trigger_source.as_str().to_string(),
            order_type: match order.engine_order.live {
                OrderType::Market => "market".to_string(),
                OrderType::Limit => "limit".to_string(),
            },
            state: order.state.as_str().to_string(),
            decision_id: order.decision_id.map(|id| id.to_string()),
            created_seq: order.created_seq,
            updated_seq: order.updated_seq,
        }
    }
}

/// A durable mark-price TP/SL condition. The margin/fee hold is reserved at
/// placement, so an accepted trigger cannot fail on collateral. The engine
/// payload is supplied by the caller because only the gateway knows the full
/// symbol/ticket shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionalOrder {
    pub id: OrderId,
    pub client_key: ClientKey,
    pub user: UserId,
    pub instrument: InstrumentId,
    pub side: OrderSide,
    pub price: Fixed,
    pub volume: Fixed,
    pub leverage: u32,
    pub reduce_only: bool,
    pub trigger_kind: TriggerKind,
    pub trigger_price: Fixed,
    pub trigger_source: TriggerSource,
    pub hold_id: HoldId,
    pub hold_asset: AssetId,
    pub hold_amount: Fixed,
    /// Set once the condition fires; the decision and the submitted order share
    /// the conditional's order id.
    pub decision_id: Option<DecisionId>,
    pub engine_order: Order,
    pub state: ConditionalState,
    pub created_seq: u64,
    pub updated_seq: u64,
}

/// JSON-safe view of a mark decision. The order id is a full-width u128 and
/// is rendered as a string by the read API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionRecordView {
    pub decision_id: String,
    pub order_id: String,
    pub user: UserId,
    pub instrument: InstrumentId,
    pub trigger_kind: String,
    pub trigger_price: Fixed,
    pub position_seq: u64,
    pub mark_epoch: u64,
    pub mark: Fixed,
    pub reason: String,
    pub evidence: String,
    pub created_seq: u64,
}

impl From<DecisionRecord> for DecisionRecordView {
    fn from(record: DecisionRecord) -> Self {
        Self {
            decision_id: record.decision_id.to_string(),
            order_id: record.order_id.to_string(),
            user: record.user,
            instrument: record.instrument,
            trigger_kind: record.trigger_kind.as_str().to_string(),
            trigger_price: record.trigger_price,
            position_seq: record.position_seq,
            mark_epoch: record.mark_epoch,
            mark: record.mark,
            reason: record.reason,
            evidence: record.evidence,
            created_seq: record.created_seq,
        }
    }
}

/// The durable audit record of a mark-based trigger decision. `apply` stores
/// the decision and never re-evaluates it against a later mark.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionRecord {
    pub decision_id: DecisionId,
    pub order_id: OrderId,
    pub user: UserId,
    pub instrument: InstrumentId,
    pub trigger_kind: TriggerKind,
    pub trigger_price: Fixed,
    pub position_seq: u64,
    pub mark_epoch: u64,
    pub mark: Fixed,
    pub reason: String,
    pub evidence: String,
    pub created_seq: u64,
}

/// Per-target close-only gate. A lost cross-cell posting or a stale routing
/// table moves the target close-only until an operator reconciles it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetStatus {
    pub target: TargetId,
    pub close_only: bool,
    pub reason: String,
    pub updated_seq: u64,
}

/// A replicated sequence→cell binding recorded when the dispatcher binds an
/// engine order. The D21 router reads this log to route each symbol stream
/// once instead of fanning every page out to every cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouterBinding {
    pub target: TargetId,
    pub engine_sequence: u64,
    pub order_id: OrderId,
    pub user: UserId,
    pub cell: u32,
    pub seq: u64,
}

/// One page of the retained sequence→cell binding log plus the replicated
/// watermark. Bindings at or below `watermark` have been evicted; a router may
/// safely drop its local copies and must not rely on replaying them again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingPage {
    pub watermark: u64,
    pub bindings: Vec<RouterBinding>,
}

/// JSON-safe view of a router binding. `OrderId` is a full-width u128 and
/// `serde_json::Value` cannot hold every u128 as a number, so the read API
/// carries the order id as a decimal string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouterBindingView {
    pub target: TargetId,
    pub engine_sequence: u64,
    pub order_id: String,
    pub user: UserId,
    pub cell: u32,
    pub seq: u64,
}

impl From<RouterBinding> for RouterBindingView {
    fn from(binding: RouterBinding) -> Self {
        Self {
            target: binding.target,
            engine_sequence: binding.engine_sequence,
            order_id: binding.order_id.to_string(),
            user: binding.user,
            cell: binding.cell,
            seq: binding.seq,
        }
    }
}

impl RouterBindingView {
    pub fn into_binding(self) -> Result<RouterBinding, String> {
        Ok(RouterBinding {
            target: self.target,
            engine_sequence: self.engine_sequence,
            order_id: self
                .order_id
                .parse()
                .map_err(|error| format!("invalid binding order id: {error}"))?,
            user: self.user,
            cell: self.cell,
            seq: self.seq,
        })
    }
}

/// JSON-safe one-page binding read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingPageView {
    pub watermark: u64,
    pub bindings: Vec<RouterBindingView>,
}

impl From<BindingPage> for BindingPageView {
    fn from(page: BindingPage) -> Self {
        Self {
            watermark: page.watermark,
            bindings: page
                .bindings
                .into_iter()
                .map(RouterBindingView::from)
                .collect(),
        }
    }
}

impl BindingPageView {
    pub fn into_page(self) -> Result<BindingPage, String> {
        Ok(BindingPage {
            watermark: self.watermark,
            bindings: self
                .bindings
                .into_iter()
                .map(RouterBindingView::into_binding)
                .collect::<Result<Vec<_>, _>>()?,
        })
    }
}

/// One side of an engine event applied to a single cell. A same-cell fill uses
/// `ApplyPerpEvents` atomically; a cross-cell fill is projected into one
/// posting per cell with the local user's role, fee and open volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerpPosting {
    pub event_id: EventId,
    pub kind: PerpEventKind,
    pub order_sequence: u64,
    pub counterparty_sequence: Option<u64>,
    pub previous_sequence: Option<u64>,
    pub side: OrderSide,
    pub price: Fixed,
    pub volume: Fixed,
    pub notional: Fixed,
    /// The fee charged to this cell's user (taker or maker side).
    pub fee: Fixed,
    pub role: PostingRole,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PostingRole {
    Taker,
    Maker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderIntent {
    pub id: OrderId,
    pub client_key: ClientKey,
    pub user: UserId,
    pub instrument: InstrumentId,
    pub side: OrderSide,
    pub price: Fixed,
    pub volume: Fixed,
    pub filled_volume: Fixed,
    pub reduce_only: bool,
    pub leverage: u32,
    pub hold_id: HoldId,
    pub hold_asset: AssetId,
    pub hold_amount: Fixed,
    pub state: OrderState,
    pub cancel_pending: bool,
    pub pending_amend: Option<PendingAmend>,
    pub engine_id: Option<u64>,
    pub engine_sequence: Option<u64>,
    /// Engine user cell that owns this order (D21 routing). One-cell
    /// deployments use zero.
    pub cell: u32,
    /// Set when a mark-price conditional decision created this order.
    pub decision_id: Option<DecisionId>,
    /// Complete engine payload for the idempotent outbox dispatcher.
    pub engine_order: Order,
    pub created_seq: u64,
    pub updated_seq: u64,
}

impl OrderIntent {
    pub fn open_volume(&self) -> Fixed {
        Fixed::from_raw(self.volume.raw().saturating_sub(self.filled_volume.raw()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxRecord {
    pub order_id: OrderId,
    pub kind: OutboxKind,
    pub state: OutboxState,
    pub attempts: u32,
    pub seq: u64,
}

/// JSON-safe outbox view for the `outbox` read key (u128 ids as strings).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxRecordView {
    pub order_id: String,
    pub kind: OutboxKind,
    pub state: OutboxState,
    pub attempts: u32,
    pub seq: u64,
}

impl From<OutboxRecord> for OutboxRecordView {
    fn from(record: OutboxRecord) -> Self {
        Self {
            order_id: record.order_id.to_string(),
            kind: record.kind,
            state: record.state,
            attempts: record.attempts,
            seq: record.seq,
        }
    }
}

/// A short advisory claim held by one perp dispatcher. The lease is
/// replicated and survives a leader change/snapshot; an expired lease is
/// reclaimable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxLease {
    pub owner: u64,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferRecord {
    pub user: UserId,
    pub asset: AssetId,
    pub amount: Fixed,
    pub credit: bool,
}

/// Reserved high bit for spot `external_ref` values created by the bridge.
/// Regular spot deposits/withdrawals use refs below this bit, so a bridge
/// transfer cannot collide with an operator's external reference. Bridge
/// transfer ids are limited to 127 bits.
pub const BRIDGE_REF_NAMESPACE: u128 = 1 << 127;
/// Reserved namespace for insurance-pool funding ids in the transfer log.
pub const INSURANCE_REF_NAMESPACE: u128 = 1 << 126;

/// Map a bridge transfer id into the reserved spot external-ref namespace.
pub const fn bridge_external_ref(transfer_id: u128) -> u128 {
    BRIDGE_REF_NAMESPACE | transfer_id
}

/// Direction of one collateral-bridge transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeDirection {
    /// Spot user -> spot escrow -> perp collateral.
    Deposit,
    /// Perp collateral -> spot escrow -> spot user.
    Withdraw,
}

impl BridgeDirection {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Deposit => "deposit",
            Self::Withdraw => "withdraw",
        }
    }
}

/// Durable progress of one bridge transfer. The spot leg uses
/// `BridgeWithdraw` then `Deposit` with a reserved escrow user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeState {
    Pending,
    /// Deposit: the spot user was debited into the external boundary.
    /// Withdraw: the spot escrow was debited into the external boundary.
    SpotSourceApplied,
    /// Deposit: the external boundary was credited to the spot escrow.
    /// Withdraw: the external boundary was credited to the spot user.
    SpotDestinationApplied,
    /// Withdraw only: the perp collateral debit was applied.
    PerpApplied,
    Complete,
    Failed,
}

impl BridgeState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::SpotSourceApplied => "spot_source_applied",
            Self::SpotDestinationApplied => "spot_destination_applied",
            Self::PerpApplied => "perp_applied",
            Self::Complete => "complete",
            Self::Failed => "failed",
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Complete | Self::Failed)
    }
}

/// The next legal state for a transfer. The order is direction-specific:
/// deposits move spot first and credit perp last; withdrawals debit perp first
/// and move spot last.
pub const fn bridge_next(direction: BridgeDirection, state: BridgeState) -> Option<BridgeState> {
    match (direction, state) {
        (BridgeDirection::Deposit, BridgeState::Pending) => Some(BridgeState::SpotSourceApplied),
        (BridgeDirection::Deposit, BridgeState::SpotSourceApplied) => {
            Some(BridgeState::SpotDestinationApplied)
        }
        (BridgeDirection::Deposit, BridgeState::SpotDestinationApplied) => {
            Some(BridgeState::Complete)
        }
        (BridgeDirection::Withdraw, BridgeState::Pending) => Some(BridgeState::PerpApplied),
        (BridgeDirection::Withdraw, BridgeState::PerpApplied) => {
            Some(BridgeState::SpotSourceApplied)
        }
        (BridgeDirection::Withdraw, BridgeState::SpotSourceApplied) => {
            Some(BridgeState::SpotDestinationApplied)
        }
        (BridgeDirection::Withdraw, BridgeState::SpotDestinationApplied) => {
            Some(BridgeState::Complete)
        }
        _ => None,
    }
}

/// A replicated bridge transfer. `reason` is set only on failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeTransfer {
    pub transfer_id: TransferId,
    pub user: UserId,
    pub asset: AssetId,
    pub amount: Fixed,
    pub direction: BridgeDirection,
    pub state: BridgeState,
    pub reason: String,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub updated_seq: u64,
}

impl BridgeTransfer {
    pub const fn is_pending(&self) -> bool {
        !self.state.is_terminal()
    }
}

/// JSON read view for a bridge transfer. `TransferId` is a u128; JSON numbers
/// above 2^53 lose precision in browsers and `serde_json::Value` cannot hold
/// every u128, so reads carry the id as a decimal string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeTransferView {
    pub transfer_id: String,
    pub user: UserId,
    pub asset: AssetId,
    pub amount: Fixed,
    pub direction: BridgeDirection,
    pub state: BridgeState,
    pub reason: String,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub updated_seq: u64,
}

impl From<&BridgeTransfer> for BridgeTransferView {
    fn from(transfer: &BridgeTransfer) -> Self {
        Self {
            transfer_id: transfer.transfer_id.to_string(),
            user: transfer.user,
            asset: transfer.asset,
            amount: transfer.amount,
            direction: transfer.direction,
            state: transfer.state,
            reason: transfer.reason.clone(),
            created_ms: transfer.created_ms,
            updated_ms: transfer.updated_ms,
            updated_seq: transfer.updated_seq,
        }
    }
}

impl BridgeTransferView {
    pub fn into_transfer(self) -> Result<BridgeTransfer, String> {
        Ok(BridgeTransfer {
            transfer_id: self
                .transfer_id
                .parse()
                .map_err(|error| format!("invalid bridge transfer id: {error}"))?,
            user: self.user,
            asset: self.asset,
            amount: self.amount,
            direction: self.direction,
            state: self.state,
            reason: self.reason,
            created_ms: self.created_ms,
            updated_ms: self.updated_ms,
            updated_seq: self.updated_seq,
        })
    }
}

/// The bridge's last reconciliation observation for one collateral asset.
/// `backed` is `spot_escrow >= liability`; equality is the quiescent target,
/// but over-backing is safe while a deposit is in flight.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeBacking {
    pub asset: AssetId,
    pub spot_escrow: Fixed,
    pub liability: Fixed,
    pub backed: bool,
    pub reason: String,
    pub updated_ms: u64,
    pub updated_seq: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeStats {
    pub total: u64,
    pub pending: u64,
    pub complete: u64,
    pub failed: u64,
    pub pending_amount: Fixed,
    pub oldest_pending_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PerpEventKind {
    Fill,
    Rested,
    Cancelled,
    Triggered,
    Expired,
    Rejected,
    Amended,
}

/// One ordered engine event. `order_sequence` is the order the event is about;
/// on a fill it is the taker and `counterparty_sequence` is the maker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerpEvent {
    pub event_id: EventId,
    pub kind: PerpEventKind,
    pub order_sequence: u64,
    pub counterparty_sequence: Option<u64>,
    /// The identity before an `Amended` event; `None` for other kinds.
    pub previous_sequence: Option<u64>,
    pub side: OrderSide,
    pub price: Fixed,
    pub volume: Fixed,
    pub notional: Fixed,
    pub taker_fee: Fixed,
    pub maker_fee: Fixed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PerpCommand {
    Noop,
    ConfigureInstrument {
        spec: InstrumentSpec,
    },
    /// Perp-ledger half of the collateral bridge. Idempotent by transfer id.
    CreditCollateral {
        transfer_id: TransferId,
        user: UserId,
        asset: AssetId,
        amount: Fixed,
    },
    DebitCollateral {
        transfer_id: TransferId,
        user: UserId,
        asset: AssetId,
        amount: Fixed,
    },
    /// Reserve isolated margin and create the order/submit-outbox record.
    PlacePerpIntent {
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
        /// Complete engine order the dispatcher submits after this intent is
        /// durable. The BFF builds it from the same ticket/engine symbol.
        engine_order: Order,
    },
    CancelPerpIntent {
        order_id: OrderId,
    },
    /// Replace price/open volume and adjust the isolated-margin hold. The
    /// engine write is performed by the dispatcher; the ingestor confirms the
    /// pending terms when the replicated `Amended` event arrives.
    AmendPerpIntent {
        order_id: OrderId,
        new_price: Fixed,
        new_volume: Fixed,
        new_hold_amount: Fixed,
    },
    /// Create a durable mark-price TP/SL conditional. The initial-margin/fee
    /// hold is reserved now. `trigger_source = Last` is rejected because a
    /// last-trade stop belongs in the engine log as a normal perp intent.
    PlacePerpConditional {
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
        engine_order: Order,
    },
    CancelPerpConditional {
        order_id: OrderId,
    },
    /// Log a mark-price TP/SL decision and create the order/submit-outbox
    /// record in the same apply. The carried mark/sequence make a stale
    /// decision rejectable without reading a live mark.
    TriggerPerpConditional {
        decision_id: DecisionId,
        order_id: OrderId,
        trigger_kind: TriggerKind,
        position_seq: u64,
        mark_epoch: u64,
        mark: Fixed,
        reason: String,
        evidence: String,
    },
    /// Move a target close-only (a lost cross-cell posting) or clear the gate
    /// after reconciliation.
    SetTargetStatus {
        target: TargetId,
        close_only: bool,
        reason: String,
    },
    /// Apply one cell's side of routed engine events. Each posting carries its
    /// own fee and idempotency key; a cross-cell fill appears once in each cell.
    /// A non-empty batch advances the cell's durable engine cursor only to its
    /// last posting; the router follows it with an empty `ApplyPerpPostings`
    /// carrying the page boundary so later same-page events are not skipped.
    ApplyPerpPostings {
        target: TargetId,
        engine_id: u64,
        cursor: EventId,
        postings: Vec<PerpPosting>,
    },
    BindPerpOrder {
        order_id: OrderId,
        engine_id: u64,
        engine_sequence: u64,
        /// Engine user cell that owns the bound order; zero in one-cell mode.
        cell: u32,
    },
    RejectPerpOrder {
        order_id: OrderId,
    },
    ConfirmAmend {
        order_id: OrderId,
    },
    RejectAmend {
        order_id: OrderId,
    },
    /// The dispatcher accepted the engine amend response. This only closes the
    /// engine-write outbox record; the pending amend terms stay unconfirmed
    /// until the ingestor applies the replicated `Amended` event.
    AckAmendDispatch {
        order_id: OrderId,
    },
    CancelPerpOrder {
        order_id: OrderId,
    },
    ExpirePerpOrder {
        order_id: OrderId,
    },
    /// Apply ordered engine events for one target. The state machine resolves
    /// engine sequences to perp orders and advances the replicated cursor only
    /// when every event applies.
    ApplyPerpEvents {
        target: TargetId,
        engine_id: u64,
        events: Arc<Vec<PerpEvent>>,
    },
    /// Optional coarse mark checkpoint for read/restart freshness. This is not
    /// a live mark feed and is not required for normal fill apply.
    SetMarkCheckpoint {
        epoch: u64,
        marks: Vec<(InstrumentId, MarkPoint)>,
    },
    /// Begin a bounded, resumable funding sweep for one instrument. The
    /// caller supplies the price-weighted cumulative index (quote per base).
    BeginFundingSweep {
        instrument: InstrumentId,
        funding_epoch: u64,
        funding_index: Fixed,
        timestamp_ms: u64,
    },
    /// Settle the next bounded user range of a funding sweep. `chunk_id` makes
    /// a retry idempotent.
    SettleFundingChunk {
        instrument: InstrumentId,
        funding_epoch: u64,
        chunk_id: u64,
        funding_index: Fixed,
        max_positions: u32,
    },
    EndFundingSweep {
        instrument: InstrumentId,
        funding_epoch: u64,
    },
    /// Claim up to `limit` pending outbox records for one dispatcher. This is
    /// a replicated write: the lease lives in the ledger state and survives a
    /// leader change/restart until expiry.
    ClaimOutbox {
        worker: u64,
        now_ms: u64,
        lease_ms: u64,
        limit: u32,
        targets: Vec<TargetId>,
    },
    /// Create the replicated bridge transfer record. Idempotent by
    /// `transfer_id`; a different payload under the same id conflicts.
    BeginBridgeTransfer {
        transfer_id: TransferId,
        user: UserId,
        asset: AssetId,
        amount: Fixed,
        direction: BridgeDirection,
        now_ms: u64,
    },
    /// Advance a bridge transfer to its next legal state. Repeating the current
    /// state is idempotent.
    AdvanceBridgeTransfer {
        transfer_id: TransferId,
        to: BridgeState,
        now_ms: u64,
    },
    /// Mark a transfer failed (fatal spot/perp rejection). Complete transfers
    /// cannot be failed.
    FailBridgeTransfer {
        transfer_id: TransferId,
        reason: String,
        now_ms: u64,
    },
    /// Record the bridge reconciliation observation and gate new risk when the
    /// spot escrow does not cover perp user collateral.
    SetBridgeBacking {
        asset: AssetId,
        spot_escrow: Fixed,
        liability: Fixed,
        reason: String,
        now_ms: u64,
    },
    /// One Raft entry can carry several commands, preserving per-command
    /// sequences/responses.
    Batch {
        commands: Vec<PerpCommand>,
    },
    /// Start a mark-price liquidation decision for one isolated position.
    /// The decision record and the reduce-only market order/outbox record are
    /// created in the same apply, so a crash after the log append resumes
    /// through the normal dispatcher. A stale mark epoch or position sequence
    /// is rejected; a duplicate `decision_id` is idempotent.
    StartLiquidation {
        decision_id: DecisionId,
        user: UserId,
        instrument: InstrumentId,
        position_seq: u64,
        /// Target close volume, at most the open position size and the
        /// instrument's maximum order size.
        volume: Fixed,
        mark_epoch: u64,
        mark: Fixed,
        reason: String,
        evidence: String,
    },
    /// Fund a grouped insurance pool from the perp ledger's external boundary.
    /// This is the operator/seed path used by the lab and the fee-accrual path
    /// in production. Idempotent by `transfer_id` in the reserved insurance
    /// namespace.
    FundInsurance {
        transfer_id: TransferId,
        pool: u32,
        asset: AssetId,
        amount: Fixed,
    },
    /// Start an auctioned liquidation: the ledger pairs the reduce-only IOC
    /// with profitable engine ADL counterparties and an insurance-vault
    /// backstop at the bankruptcy price. The simple `StartLiquidation` path
    /// keeps the pre-auction behavior for compatibility and tests. Appended
    /// last so existing postcard variant indices stay stable.
    StartLiquidationAuction {
        decision_id: DecisionId,
        user: UserId,
        instrument: InstrumentId,
        position_seq: u64,
        volume: Fixed,
        mark_epoch: u64,
        mark: Fixed,
        reason: String,
        evidence: String,
    },
    /// `PlacePerpIntent` with the original client order id persisted in the
    /// ledger mapping. Appended last so existing postcard variant indices
    /// stay stable.
    PlacePerpIntentWithClientOrderId {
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
        client_order_id: String,
        engine_order: Order,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PerpErrorCode {
    InvalidInstrument,
    InstrumentExists,
    UnknownInstrument,
    UnknownOrder,
    UnknownTarget,
    UnknownSequence,
    InsufficientCollateral,
    InvalidOrder,
    DuplicateClientKey,
    TransferConflict,
    AmendPending,
    NoPendingAmend,
    StaleMark,
    StaleFunding,
    UnknownConditional,
    TriggerNotCrossed,
    StalePosition,
    TriggerSourceUnsupported,
    TargetClosed,
    DecisionConflict,
    PositionLimit,
    InvalidBatch,
    UnknownBridgeTransfer,
    InvalidBridgeTransition,
    BridgeNotBacked,
    NoLiquidationNeeded,
    UnknownInsurancePool,
}

impl PerpErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidInstrument => "invalid_instrument",
            Self::InstrumentExists => "instrument_exists",
            Self::UnknownInstrument => "unknown_instrument",
            Self::UnknownOrder => "unknown_order",
            Self::UnknownTarget => "unknown_target",
            Self::UnknownSequence => "unknown_sequence",
            Self::InsufficientCollateral => "insufficient_collateral",
            Self::InvalidOrder => "invalid_order",
            Self::DuplicateClientKey => "duplicate_client_key",
            Self::TransferConflict => "transfer_conflict",
            Self::AmendPending => "amend_pending",
            Self::NoPendingAmend => "no_pending_amend",
            Self::StaleMark => "stale_mark",
            Self::StaleFunding => "stale_funding",
            Self::UnknownConditional => "unknown_conditional",
            Self::TriggerNotCrossed => "trigger_not_crossed",
            Self::StalePosition => "stale_position",
            Self::TriggerSourceUnsupported => "trigger_source_unsupported",
            Self::TargetClosed => "target_closed",
            Self::DecisionConflict => "decision_conflict",
            Self::PositionLimit => "position_limit",
            Self::InvalidBatch => "invalid_batch",
            Self::UnknownBridgeTransfer => "unknown_bridge_transfer",
            Self::InvalidBridgeTransition => "invalid_bridge_transition",
            Self::BridgeNotBacked => "bridge_not_backed",
            Self::NoLiquidationNeeded => "no_liquidation_needed",
            Self::UnknownInsurancePool => "unknown_insurance_pool",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PerpOutcome {
    Empty,
    Configured {
        instrument: InstrumentId,
    },
    Applied {
        available: Fixed,
        held: Fixed,
    },
    Intent {
        order_id: OrderId,
        hold_id: HoldId,
        state: OrderState,
        available: Fixed,
        held: Fixed,
    },
    Bound {
        order_id: OrderId,
        engine_sequence: u64,
    },
    Ingested {
        applied: u32,
        skipped: u32,
        cursor: EventId,
    },
    MarkCheckpoint {
        epoch: u64,
        instruments: u32,
    },
    Funding {
        instrument: InstrumentId,
        epoch: u64,
        settled: u32,
        done: bool,
    },
    OutboxClaimed,
    Conditional {
        order_id: OrderId,
        hold_id: HoldId,
        state: ConditionalState,
        available: Fixed,
        held: Fixed,
    },
    Triggered {
        decision_id: DecisionId,
        order_id: OrderId,
        state: OrderState,
        available: Fixed,
        held: Fixed,
    },
    PostingsIngested {
        applied: u32,
        skipped: u32,
        cursor: EventId,
    },
    TargetStatus {
        target: TargetId,
        close_only: bool,
    },
    BridgeTransfer {
        transfer_id: TransferId,
        direction: BridgeDirection,
        state: BridgeState,
    },
    BridgeBacking {
        asset: AssetId,
        backed: bool,
    },
    Rejected {
        code: PerpErrorCode,
    },
    Batch {
        applied: u32,
    },
    Liquidation {
        decision_id: DecisionId,
        order_id: OrderId,
        volume: Fixed,
        bankruptcy_price: Fixed,
        state: OrderState,
        available: Fixed,
        held: Fixed,
    },
    InsuranceFunded {
        pool: u32,
        balance: Fixed,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerpResponse {
    pub seq: u64,
    pub outcome: PerpOutcome,
    pub records: Vec<OutboxRecord>,
    pub batch: Vec<PerpResponse>,
}

impl PerpResponse {
    pub const fn none() -> Self {
        Self {
            seq: 0,
            outcome: PerpOutcome::Empty,
            records: Vec::new(),
            batch: Vec::new(),
        }
    }

    pub const fn is_ok(&self) -> bool {
        matches!(
            self.outcome,
            PerpOutcome::Empty
                | PerpOutcome::Configured { .. }
                | PerpOutcome::Applied { .. }
                | PerpOutcome::Intent { .. }
                | PerpOutcome::Bound { .. }
                | PerpOutcome::Ingested { .. }
                | PerpOutcome::MarkCheckpoint { .. }
                | PerpOutcome::Funding { .. }
                | PerpOutcome::Liquidation { .. }
                | PerpOutcome::InsuranceFunded { .. }
                | PerpOutcome::OutboxClaimed
                | PerpOutcome::Conditional { .. }
                | PerpOutcome::Triggered { .. }
                | PerpOutcome::PostingsIngested { .. }
                | PerpOutcome::TargetStatus { .. }
                | PerpOutcome::BridgeTransfer { .. }
                | PerpOutcome::BridgeBacking { .. }
                | PerpOutcome::Batch { .. }
        )
    }
}

/// Public account view: perp collateral only. Spot balances live in the spot
/// ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountView {
    pub available: Fixed,
    pub held: Fixed,
    pub seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderView {
    pub order: OrderIntent,
    pub submit: OutboxState,
    pub cancel: Option<OutboxState>,
    pub amend: Option<OutboxState>,
    /// Durable client order id persisted with the ledger mapping (#63a).
    #[serde(default)]
    pub client_order_id: Option<String>,
}

/// One order predicate watched by the additive `WaitOrders` RPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitOrder {
    pub order_id: OrderId,
    pub kind: OutboxKind,
    pub wait_ms: u64,
}

/// JSON-safe wire mirror for order-read RPCs: 128-bit ids are decimal strings
/// because JSON numbers cannot carry the full u128 range.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderViewJson {
    pub order: OrderIntentJson,
    pub submit: OutboxState,
    pub cancel: Option<OutboxState>,
    pub amend: Option<OutboxState>,
    pub client_order_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderIntentJson {
    pub id: String,
    pub client_key: String,
    pub user: UserId,
    pub instrument: InstrumentId,
    pub side: OrderSide,
    pub price: Fixed,
    pub volume: Fixed,
    pub filled_volume: Fixed,
    pub reduce_only: bool,
    pub leverage: u32,
    pub hold_id: String,
    pub hold_asset: AssetId,
    pub hold_amount: Fixed,
    pub state: OrderState,
    pub cancel_pending: bool,
    pub pending_amend: Option<PendingAmend>,
    pub engine_id: Option<u64>,
    pub engine_sequence: Option<u64>,
    pub cell: u32,
    pub decision_id: Option<String>,
    pub engine_order: Order,
    pub created_seq: u64,
    pub updated_seq: u64,
}

impl From<&OrderView> for OrderViewJson {
    fn from(view: &OrderView) -> Self {
        let order = &view.order;
        Self {
            order: OrderIntentJson {
                id: order.id.to_string(),
                client_key: order.client_key.to_string(),
                user: order.user,
                instrument: order.instrument,
                side: order.side,
                price: order.price,
                volume: order.volume,
                filled_volume: order.filled_volume,
                reduce_only: order.reduce_only,
                leverage: order.leverage,
                hold_id: order.hold_id.to_string(),
                hold_asset: order.hold_asset,
                hold_amount: order.hold_amount,
                state: order.state,
                cancel_pending: order.cancel_pending,
                pending_amend: order.pending_amend,
                engine_id: order.engine_id,
                engine_sequence: order.engine_sequence,
                cell: order.cell,
                decision_id: order.decision_id.map(|id| id.to_string()),
                engine_order: order.engine_order,
                created_seq: order.created_seq,
                updated_seq: order.updated_seq,
            },
            submit: view.submit,
            cancel: view.cancel,
            amend: view.amend,
            client_order_id: view.client_order_id.clone(),
        }
    }
}

impl TryFrom<OrderViewJson> for OrderView {
    type Error = String;

    fn try_from(view: OrderViewJson) -> Result<Self, Self::Error> {
        let order = view.order;
        Ok(Self {
            order: OrderIntent {
                id: order
                    .id
                    .parse()
                    .map_err(|_| "invalid order id".to_string())?,
                client_key: order
                    .client_key
                    .parse()
                    .map_err(|_| "invalid client key".to_string())?,
                user: order.user,
                instrument: order.instrument,
                side: order.side,
                price: order.price,
                volume: order.volume,
                filled_volume: order.filled_volume,
                reduce_only: order.reduce_only,
                leverage: order.leverage,
                hold_id: order
                    .hold_id
                    .parse()
                    .map_err(|_| "invalid hold id".to_string())?,
                hold_asset: order.hold_asset,
                hold_amount: order.hold_amount,
                state: order.state,
                cancel_pending: order.cancel_pending,
                pending_amend: order.pending_amend,
                engine_id: order.engine_id,
                engine_sequence: order.engine_sequence,
                cell: order.cell,
                decision_id: match order.decision_id {
                    Some(id) => Some(id.parse().map_err(|_| "invalid decision id".to_string())?),
                    None => None,
                },
                engine_order: order.engine_order,
                created_seq: order.created_seq,
                updated_seq: order.updated_seq,
            },
            submit: view.submit,
            cancel: view.cancel,
            amend: view.amend,
            client_order_id: view.client_order_id,
        })
    }
}

/// JSON-safe view of an engine-order ADL/backstop auction order. Order and
/// decision ids are serialized as strings because they exceed `serde_json`'s
/// u64 number range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskOrderView {
    pub id: String,
    pub user: UserId,
    pub instrument: InstrumentId,
    pub side: OrderSide,
    pub price: Fixed,
    pub volume: Fixed,
    pub filled_volume: Fixed,
    pub reduce_only: bool,
    pub state: String,
    pub engine_sequence: Option<u64>,
    pub decision_id: Option<String>,
}

impl From<OrderIntent> for RiskOrderView {
    fn from(order: OrderIntent) -> Self {
        Self {
            id: order.id.to_string(),
            user: order.user,
            instrument: order.instrument,
            side: order.side,
            price: order.price,
            volume: order.volume,
            filled_volume: order.filled_volume,
            reduce_only: order.reduce_only,
            state: order.state.as_str().to_string(),
            engine_sequence: order.engine_sequence,
            decision_id: order.decision_id.map(|id| id.to_string()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PositionView {
    pub position: Position,
    pub mark: Option<MarkPoint>,
}

/// One coherent per-user read: collateral, positions, conditionals, bridge
/// history and the instrument risk snapshot. The BFF uses this as its 1 Hz
/// poll unit so a user request does not fan out into separate ledger RPCs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserStateView {
    pub user: UserId,
    pub asset: AssetId,
    pub instrument: InstrumentId,
    pub account: AccountView,
    pub positions: Vec<PositionView>,
    pub conditionals: Vec<ConditionalOrderView>,
    pub transfers: Vec<BridgeTransferView>,
    pub mark: Option<MarkPoint>,
    pub instrument_risk: Option<InstrumentRiskView>,
    pub account_risk: Option<PositionRisk>,
    pub seq: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerpStats {
    pub accounts: u64,
    pub holds: u64,
    pub instruments: u64,
    pub positions: u64,
    pub orders: u64,
    pub conditional_orders: u64,
    pub decisions: u64,
    pub bindings: u64,
    pub pending_outbox: u64,
    pub outbox_leases: u64,
    pub funding_sweeps: u64,
    pub insurance_pools: u64,
    pub liquidations: u64,
    pub bridge_pending: u64,
    pub bridge_complete: u64,
    pub bridge_failed: u64,
    pub seq: u64,
}

// Shared plumbing (network/api/store) uses the historical `Ledger*` names.
// The authoritative payloads are the perp types above; a later mechanical
// rename can remove these aliases without changing the wire/snapshot schema.
pub type LedgerCommand = PerpCommand;
pub type LedgerResponse = PerpResponse;
pub type LedgerOutcome = PerpOutcome;

impl std::fmt::Display for PerpCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Noop => f.write_str("noop"),
            Self::ConfigureInstrument { spec } => {
                write!(f, "configure_instrument({})", spec.instrument_id)
            }
            Self::CreditCollateral {
                transfer_id,
                user,
                asset,
                ..
            } => write!(f, "credit_collateral({transfer_id},{user},{asset})"),
            Self::DebitCollateral {
                transfer_id,
                user,
                asset,
                ..
            } => write!(f, "debit_collateral({transfer_id},{user},{asset})"),
            Self::PlacePerpIntent {
                order_id,
                user,
                instrument,
                ..
            } => write!(f, "place_perp({order_id},{user},{instrument})"),
            Self::PlacePerpIntentWithClientOrderId {
                order_id,
                user,
                instrument,
                client_order_id,
                ..
            } => write!(
                f,
                "place_perp({order_id},{user},{instrument},client_order_id={client_order_id})"
            ),
            Self::CancelPerpIntent { order_id } => write!(f, "cancel_perp({order_id})"),
            Self::AmendPerpIntent {
                order_id,
                new_price,
                new_volume,
                ..
            } => write!(f, "amend_perp({order_id},{new_price},{new_volume})"),
            Self::PlacePerpConditional {
                order_id,
                trigger_kind,
                trigger_price,
                ..
            } => write!(
                f,
                "place_perp_conditional({order_id},{},{trigger_price})",
                trigger_kind.as_str()
            ),
            Self::CancelPerpConditional { order_id } => {
                write!(f, "cancel_perp_conditional({order_id})")
            }
            Self::TriggerPerpConditional {
                decision_id,
                order_id,
                mark,
                ..
            } => write!(
                f,
                "trigger_perp_conditional({decision_id},{order_id},{mark})"
            ),
            Self::SetTargetStatus {
                target, close_only, ..
            } => write!(f, "set_target_status({target},{close_only})"),
            Self::ApplyPerpPostings {
                target, postings, ..
            } => write!(f, "apply_perp_postings({target},{})", postings.len()),
            Self::BindPerpOrder {
                order_id,
                engine_sequence,
                cell,
                ..
            } => write!(f, "bind_perp({order_id},{engine_sequence},{cell})"),
            Self::RejectPerpOrder { order_id } => write!(f, "reject_perp({order_id})"),
            Self::ConfirmAmend { order_id } => write!(f, "confirm_amend({order_id})"),
            Self::RejectAmend { order_id } => write!(f, "reject_amend({order_id})"),
            Self::AckAmendDispatch { order_id } => write!(f, "ack_amend_dispatch({order_id})"),
            Self::CancelPerpOrder { order_id } => write!(f, "cancel_perp_order({order_id})"),
            Self::ExpirePerpOrder { order_id } => write!(f, "expire_perp({order_id})"),
            Self::ApplyPerpEvents { target, events, .. } => {
                write!(f, "apply_perp_events({target},{})", events.len())
            }
            Self::SetMarkCheckpoint { epoch, marks } => {
                write!(f, "set_mark_checkpoint({epoch},{})", marks.len())
            }
            Self::BeginFundingSweep {
                instrument,
                funding_epoch,
                ..
            } => {
                write!(f, "begin_funding_sweep({instrument},{funding_epoch})")
            }
            Self::SettleFundingChunk {
                instrument,
                funding_epoch,
                chunk_id,
                ..
            } => {
                write!(
                    f,
                    "settle_funding_chunk({instrument},{funding_epoch},{chunk_id})"
                )
            }
            Self::EndFundingSweep {
                instrument,
                funding_epoch,
            } => {
                write!(f, "end_funding_sweep({instrument},{funding_epoch})")
            }
            Self::StartLiquidation {
                decision_id,
                user,
                instrument,
                volume,
                ..
            } => write!(
                f,
                "start_liquidation({decision_id},{user},{instrument},{volume})"
            ),
            Self::StartLiquidationAuction {
                decision_id,
                user,
                instrument,
                volume,
                ..
            } => write!(
                f,
                "start_liquidation_auction({decision_id},{user},{instrument},{volume})"
            ),
            Self::FundInsurance {
                transfer_id,
                pool,
                amount,
                ..
            } => write!(f, "fund_insurance({transfer_id},{pool},{amount})"),
            Self::ClaimOutbox {
                worker,
                limit,
                targets,
                ..
            } => {
                write!(
                    f,
                    "claim_outbox(worker={worker},limit={limit},targets={})",
                    targets.len()
                )
            }
            Self::BeginBridgeTransfer {
                transfer_id,
                direction,
                ..
            } => write!(
                f,
                "begin_bridge_transfer({transfer_id},{})",
                direction.as_str()
            ),
            Self::AdvanceBridgeTransfer {
                transfer_id, to, ..
            } => write!(f, "advance_bridge_transfer({transfer_id},{})", to.as_str()),
            Self::FailBridgeTransfer { transfer_id, .. } => {
                write!(f, "fail_bridge_transfer({transfer_id})")
            }
            Self::SetBridgeBacking { asset, .. } => {
                write!(f, "set_bridge_backing(asset={asset})")
            }
            Self::Batch { commands } => write!(f, "batch({})", commands.len()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arc_event_page_keeps_the_vec_postcard_shape() {
        let event = PerpEvent {
            event_id: EventId {
                log_index: 7,
                ordinal: 0,
            },
            kind: PerpEventKind::Rested,
            order_sequence: 9,
            counterparty_sequence: None,
            previous_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::ZERO,
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
        };
        let legacy = postcard::to_allocvec(&vec![event]).unwrap();
        let shared = postcard::to_allocvec(&Arc::new(vec![event])).unwrap();
        assert_eq!(shared, legacy);
        let decoded: Arc<Vec<PerpEvent>> = postcard::from_bytes(&legacy).unwrap();
        assert_eq!(decoded.as_slice(), &[event]);
    }

    #[test]
    fn bridge_transfer_view_keeps_large_ids_as_strings() {
        let transfer = BridgeTransfer {
            transfer_id: u128::MAX >> 1,
            user: 7,
            asset: 2,
            amount: Fixed::from_units(10),
            direction: BridgeDirection::Deposit,
            state: BridgeState::SpotSourceApplied,
            reason: String::new(),
            created_ms: 1,
            updated_ms: 2,
            updated_seq: 3,
        };
        let view = BridgeTransferView::from(&transfer);
        let json = serde_json::to_value(&view).unwrap();
        assert!(json["transfer_id"].is_string());
        let decoded: BridgeTransferView = serde_json::from_value(json).unwrap();
        assert_eq!(decoded.into_transfer().unwrap(), transfer);
    }
}
