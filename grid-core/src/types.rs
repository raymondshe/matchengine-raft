//! Pure data types for the grid state machine.
//!
//! No type in this module performs I/O, reads a clock or depends on a product wire schema.

use crate::fixed::Fixed;

/// Version of the grid semantics stored on every strategy; incremented on any behavioral change.
pub const GRID_SEMANTICS_VERSION: u32 = 1;

/// Bounded number of accepted fill keys retained for idempotent replay in core state.
pub const MAX_SEEN_FILLS: usize = 256;

macro_rules! id_type {
    ($name:ident, $doc:expr) => {
        #[doc = $doc]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub u64);
    };
}

id_type!(
    StrategyId,
    "Ledger-allocated strategy identifier within one product cell."
);
id_type!(AssetId, "Product-local asset identifier.");
id_type!(
    InstrumentId,
    "Product-local instrument or contract identifier."
);
id_type!(ChildKey, "Deterministic managed-child identifier.");
id_type!(
    TransferKey,
    "Deterministic parent↔strategy transfer identifier."
);
id_type!(DecisionId, "Deterministic observation decision identifier.");
id_type!(CloseKey, "Deterministic close intent identifier.");
id_type!(FillKey, "Engine fill identity projected into grid core.");
id_type!(
    IntentId,
    "Ledger order-intent identity referenced by effects."
);

/// Order side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    /// The opposite side used for replenishment.
    pub const fn opposite(self) -> Self {
        match self {
            Self::Buy => Self::Sell,
            Self::Sell => Self::Buy,
        }
    }

    /// Signed inventory delta of a fill of this side.
    pub const fn signed_delta(self, qty: Fixed) -> Option<Fixed> {
        match self {
            Self::Buy => Some(qty),
            Self::Sell => qty.checked_neg(),
        }
    }
}

/// Product family; product adapters translate to concrete ledger rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Product {
    Spot,
    Perpetual,
    Delivery,
    /// Foreign-exchange spot pairs (e.g. EUR/USD): base/quote inventory grid,
    /// pip tick and lot step, quote-currency fees, no funding or expiry.
    ForEx,
}

impl Product {
    /// Whether the product supports short positions.
    pub const fn supports_short(self) -> bool {
        matches!(self, Self::Perpetual | Self::Delivery)
    }

    /// Whether the product is funded with both base and quote inventory.
    pub const fn uses_base_quote_envelope(self) -> bool {
        matches!(self, Self::Spot | Self::ForEx)
    }
}

/// Directional grid mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    Long,
    Short,
    Neutral,
}

/// Level spacing rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Spacing {
    Arithmetic,
    Geometric,
}

/// Action on leaving the configured band.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RangeAction {
    Pause,
    Close,
}

/// Start-trigger direction relative to the trigger price.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TriggerDirection {
    Above,
    Below,
}

/// Optional armed start trigger.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Trigger {
    pub price: Fixed,
    pub direction: TriggerDirection,
}

impl Trigger {
    /// Whether `price` crosses this trigger.
    pub fn crossed_by(self, price: Fixed) -> bool {
        match self.direction {
            TriggerDirection::Above => price >= self.price,
            TriggerDirection::Below => price <= self.price,
        }
    }
}

/// Immutable strategy parameters (risk fields are stored separately on `GridStrategy`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridParams {
    pub product: Product,
    pub mode: Mode,
    pub lower_price: Fixed,
    pub upper_price: Fixed,
    pub grid_count: u32,
    pub spacing: Spacing,
    pub quantity_per_grid: Fixed,
    pub leverage: u32,
    pub initial_position: Fixed,
    pub reference_price: Option<Fixed>,
    pub start_trigger: Option<Trigger>,
    pub take_profit: Option<Fixed>,
    pub stop_loss: Option<Fixed>,
    pub range_action: Option<RangeAction>,
}

/// Normalized product rules supplied by the owning ledger adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProductRules {
    pub base_asset: AssetId,
    pub quote_asset: AssetId,
    pub margin_asset: AssetId,
    pub price_tick: Fixed,
    pub qty_step: Fixed,
    /// Minimum transfer increment for parent↔strategy funds (asset currency precision).
    pub transfer_step: Fixed,
    pub min_qty: Fixed,
    pub max_grid_count: u32,
    pub allow_short: bool,
    pub allow_cross_zero: bool,
    pub max_leverage: u32,
    /// Advisory fee reserve in basis points of gross notional/quantity.
    pub fee_buffer_bps: u64,
    /// Initial margin rate in basis points for derivatives (0 for spot).
    pub initial_margin_rate_bps: u64,
    /// Extra collateral buffer required after a take-funds on derivatives.
    pub min_health_buffer: Fixed,
}

/// Strategy lifecycle status.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GridStatus {
    Armed,
    Active,
    Paused,
    Stopping,
    Stopped,
    Completed,
    Liquidated,
    Expired,
    Failed,
}

impl GridStatus {
    /// Whether no new child orders may be created in this state.
    pub const fn is_fenced(self) -> bool {
        matches!(
            self,
            Self::Stopping
                | Self::Stopped
                | Self::Completed
                | Self::Liquidated
                | Self::Expired
                | Self::Failed
        )
    }

    /// Whether the state is terminal.
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Stopped | Self::Completed | Self::Liquidated | Self::Expired | Self::Failed
        )
    }
}

/// Target outcome of an in-progress fence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FenceTarget {
    None,
    Pause,
    Stop,
    Close,
}

/// Why a strategy was fenced, halted or failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StopReason {
    Triggered,
    Resumed,
    CancelledBeforeTrigger,
    UserPause,
    UserStop,
    UserClose,
    TakeProfit,
    StopLoss,
    RangeExit,
    RiskReplenishBlocked,
    OrderLimitBacklog,
    ChildMissing,
    Liquidation,
    Expiry,
    MarketHours,
    Operator,
    InsufficientFunds,
    ReferenceOutOfRange,
    PostOnlyRejected,
}

/// Type of a durable pending action recorded when a step cannot complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PendingKind {
    Replenishment,
    Activation,
    Close,
    ChildMissing,
}

/// Durable pending action emitted by core and persisted by the ledger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingAction {
    pub key: u64,
    pub kind: PendingKind,
    pub reason: StopReason,
    pub revision: u64,
}

/// Per-level ladder progress.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Level {
    pub price: Fixed,
    pub side: Side,
    pub state: LevelState,
    pub filled_qty: Fixed,
    pub working_children: u32,
}

/// State of a single ladder level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LevelState {
    Dormant,
    Working,
    Filled,
    Cancelled,
}

/// Pure strategy state owned by the product ledger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridState {
    pub strategy_id: StrategyId,
    pub semantics_version: u32,
    pub params: GridParams,
    pub status: GridStatus,
    pub fence_target: FenceTarget,
    pub halt_reason: Option<StopReason>,
    pub stop_reason: Option<StopReason>,
    pub revision: u64,
    pub levels: Vec<Level>,
    /// Net signed inventory/position attributable to this strategy.
    pub filled_qty: Fixed,
    pub cancelled_qty: Fixed,
    pub last_fill_seq: u64,
    pub seen_fills: Vec<FillKey>,
    pub pending_actions: Vec<PendingAction>,
    pub decision_watermark: u64,
    pub next_slice: u32,
    pub reference: Option<Fixed>,
}

impl GridState {
    /// Count of working children across the ladder.
    pub fn working_children(&self) -> u32 {
        self.levels.iter().map(|level| level.working_children).sum()
    }
}

/// Authoritative asset balances and reservations supplied by the product adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetBalance {
    pub asset: AssetId,
    pub free: Fixed,
    pub held: Fixed,
    /// Unheld portion of the remaining ladder envelope required for normal oscillation.
    pub remaining_envelope: Fixed,
    /// Remaining worst-case fee reserve.
    pub fee_reserve: Fixed,
    /// Margin backing the current position (derivatives).
    pub position_margin: Fixed,
    /// Extra health buffer (derivatives margin asset, zero otherwise).
    pub health_buffer: Fixed,
}

impl AssetBalance {
    /// Additional reserve required beyond balances already moved to `held`.
    ///
    /// `free` is the product's Available bucket (excludes holds), so holds are
    /// not subtracted a second time.
    pub fn required_reserve(&self) -> Option<Fixed> {
        self.remaining_envelope
            .checked_add(self.fee_reserve)?
            .checked_add(self.position_margin)?
            .checked_add(self.health_buffer)
    }

    /// Free balance above the required reserve.
    pub fn takeable(&self) -> Option<Fixed> {
        Some(
            self.free
                .checked_sub(self.required_reserve()?)?
                .max(Fixed::ZERO),
        )
    }
}

/// Summary of authoritative strategy account state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrategySnapshot {
    pub assets: Vec<AssetBalance>,
}

/// Reserve by asset id.
pub type ReserveByAsset = Vec<(AssetId, Fixed)>;

/// Normalized price observation carrying ledger-visible evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PriceObservation {
    pub price: Fixed,
    pub epoch: u64,
    pub source: ObservationSource,
}

/// Source of a price observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ObservationSource {
    LastTrade,
    Mark,
}

/// Input to `plan`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanInput {
    pub strategy_id: StrategyId,
    /// Committed revision for immediate create (1) or trigger activation (`armed.revision + 1`).
    pub revision: u64,
    pub params: GridParams,
    pub rules: ProductRules,
    pub reference: PriceObservation,
}

/// Result of `plan`: initial committed state and the ordered effects to apply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub state: GridState,
    pub effects: Vec<Effect>,
}

/// Engine fill projected into core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridFill {
    pub key: FillKey,
    pub seq: u64,
    pub level: u32,
    pub side: Side,
    pub qty: Fixed,
}

/// Terminal outcome of a managed child.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChildOutcome {
    pub key: ChildKey,
    pub level: u32,
    pub side: Side,
    pub filled_qty: Fixed,
    pub cancelled_qty: Fixed,
}

/// Kind of observation decision submitted by the stateless observer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ObservationKind {
    StartTrigger,
    TakeProfit,
    StopLoss,
    RangeExit,
}

/// Evidence-bearing observation decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObservationDecision {
    pub decision_id: DecisionId,
    pub epoch: u64,
    pub revision: u64,
    pub kind: ObservationKind,
    pub price: Fixed,
    pub source: ObservationSource,
}

/// Direction of a live parent↔strategy transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TransferDirection {
    Add,
    Take,
}

/// Idempotent live funds transfer command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FundsTransfer {
    pub key: TransferKey,
    pub direction: TransferDirection,
    pub asset: AssetId,
    pub amount: Fixed,
    pub expected_revision: Option<u64>,
}

/// Pure effects returned by grid-core; product adapters turn them into ledger commands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    TransferFromOwner {
        asset: AssetId,
        amount: Fixed,
        key: TransferKey,
    },
    TransferToOwner {
        asset: AssetId,
        amount: Fixed,
        key: TransferKey,
    },
    OpenChild {
        key: ChildKey,
        level: u32,
        side: Side,
        qty: Fixed,
        price: Fixed,
        source_fill: Option<FillKey>,
    },
    CancelChildren {
        revision: u64,
    },
    SetStatus {
        status: GridStatus,
        reason: StopReason,
        revision: u64,
    },
    ScheduleClose {
        key: CloseKey,
    },
    RecordPending {
        action: PendingAction,
    },
    Emit {
        event: GridEvent,
    },
}

/// Audit/stream events emitted by core transitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridEvent {
    Activated,
    Filled(FillKey),
    Decision(DecisionId),
    Transfer(TransferKey),
    Fenced(StopReason),
    Reconciled(ChildKey),
}

/// Typed errors returned by core validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridError {
    InvalidParams,
    InvalidPrecision,
    DuplicateLevel,
    InvalidReference,
    ReferenceOnLevel,
    StaleObservation,
    StaleRevision,
    DuplicateFill,
    InvalidFill,
    Fenced,
    ModeBoundViolation,
    InsufficientFreeBalance,
    InvalidTransferState,
    InvalidState,
    Overflow,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn side_helpers_cover_both_directions() {
        assert_eq!(Side::Buy.opposite(), Side::Sell);
        assert_eq!(Side::Sell.opposite(), Side::Buy);
        assert_eq!(
            Side::Buy.signed_delta(Fixed::from_units(3)),
            Some(Fixed::from_units(3))
        );
        assert_eq!(
            Side::Sell.signed_delta(Fixed::from_units(3)),
            Some(Fixed::from_units(-3))
        );
    }

    #[test]
    fn product_and_status_helpers() {
        assert!(!Product::Spot.supports_short());
        assert!(Product::Perpetual.supports_short());
        assert!(Product::Delivery.supports_short());
        assert!(!Product::ForEx.supports_short());
        assert!(Product::Spot.uses_base_quote_envelope());
        assert!(Product::ForEx.uses_base_quote_envelope());
        assert!(!Product::Perpetual.uses_base_quote_envelope());
        assert!(GridStatus::Stopping.is_fenced());
        assert!(!GridStatus::Stopping.is_terminal());
        assert!(GridStatus::Completed.is_terminal());
        assert!(!GridStatus::Active.is_fenced());
    }

    #[test]
    fn trigger_crossing_and_working_children() {
        let above = Trigger {
            price: Fixed::from_units(100),
            direction: TriggerDirection::Above,
        };
        assert!(above.crossed_by(Fixed::from_units(100)));
        assert!(!above.crossed_by(Fixed::from_units(99)));
        let below = Trigger {
            direction: TriggerDirection::Below,
            ..above
        };
        assert!(below.crossed_by(Fixed::from_units(99)));
        assert!(!below.crossed_by(Fixed::from_units(101)));
    }
}
