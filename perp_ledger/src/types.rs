//! Replicated perpetual-ledger commands, state views and wire types.
//!
//! This is the perp ledger's own schema (wire/snapshot v3). It deliberately
//! shares the compact fixed-width style of the spot ledger: ids are integers,
//! prices/quantities are 18-scale `Fixed`, and the Raft/gRPC envelope uses
//! postcard.
//!
//! The implemented slice covers:
//! - instruments, margin tiers and funding notional;
//! - perp collateral accounts/holds (USDT, perp ledger only);
//! - idempotent bridge credit/debit by `transfer_id`;
//! - perp order intents and a submit/cancel outbox;
//! - ordered engine events and the isolated margin/PnL lifecycle;
//! - a long/short per-instrument liquidation index and risk views;
//! - price-weighted funding state plus bounded funding sweeps;
//! - grouped insurance-pool registration;
//! - mark checkpoints (read/backstop only, not a tick stream).

use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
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
    pub engine_id: Option<u64>,
    pub engine_sequence: Option<u64>,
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
    BindPerpOrder {
        order_id: OrderId,
        engine_id: u64,
        engine_sequence: u64,
    },
    RejectPerpOrder {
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
        events: Vec<PerpEvent>,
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
    /// One Raft entry can carry several commands, preserving per-command
    /// sequences/responses.
    Batch {
        commands: Vec<PerpCommand>,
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
    StaleMark,
    StaleFunding,
    PositionLimit,
    InvalidBatch,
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
            Self::StaleMark => "stale_mark",
            Self::StaleFunding => "stale_funding",
            Self::PositionLimit => "position_limit",
            Self::InvalidBatch => "invalid_batch",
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
    Rejected {
        code: PerpErrorCode,
    },
    Batch {
        applied: u32,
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
                | PerpOutcome::OutboxClaimed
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PositionView {
    pub position: Position,
    pub mark: Option<MarkPoint>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerpStats {
    pub accounts: u64,
    pub holds: u64,
    pub instruments: u64,
    pub positions: u64,
    pub orders: u64,
    pub pending_outbox: u64,
    pub outbox_leases: u64,
    pub funding_sweeps: u64,
    pub insurance_pools: u64,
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
            Self::CancelPerpIntent { order_id } => write!(f, "cancel_perp({order_id})"),
            Self::BindPerpOrder {
                order_id,
                engine_sequence,
                ..
            } => write!(f, "bind_perp({order_id},{engine_sequence})"),
            Self::RejectPerpOrder { order_id } => write!(f, "reject_perp({order_id})"),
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
            Self::Batch { commands } => write!(f, "batch({})", commands.len()),
        }
    }
}
