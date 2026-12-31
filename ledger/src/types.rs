//! Replicated ledger commands and responses.
//!
//! The internal hot path uses compact fixed-width identifiers and a binary
//! postcard payload. There are no `String` fields on the success path: asset
//! codes are interned to `AssetId`, hold/intent ids are `u128`, and errors use
//! a compact enum. This keeps the Raft entry, snapshot and gRPC payload small
//! and allocation-free for ordinary commands.

use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use serde::Deserialize;
use serde::Serialize;

pub type UserId = u64;
pub type AssetId = u32;
pub type HoldId = u128;
pub type ExternalRef = u128;
pub type OrderId = u128;
pub type ClientKey = u128;
pub type TargetId = u64;
pub type SettlementId = u128;
/// `(target, engine_id, log_index, ordinal)` of an applied fill.
///
/// Every target has an independent engine event-log sequence, and multiple
/// spot targets share one ledger state, so the target id is part of the
/// dedupe key. Keying only by engine id/log index/ordinal collides across
/// targets that share an engine id (the quickstart configures all spot
/// targets with `engineId: 0`).
pub type FillKey = (TargetId, u64, u64, u32);

/// Stable numeric id for an asset code.
///
/// The order BFF, the seed CLI and the ledger all derive the same id from the
/// asset code, so the single-cell lab needs no asset registry. A production
/// deployment should replace this with explicit ids from the custody/asset
/// service; changing the function is a ledger-wide migration.
pub fn asset_id(code: &str) -> u32 {
    let hash = blake3::hash(code.as_bytes());
    u32::from_le_bytes(hash.as_bytes()[..4].try_into().expect("4-byte hash")).max(1)
}

/// Deterministic engine cancel key shared by the inline BFF dispatcher and the
/// standalone outbox dispatcher. Both must send the same key so a duplicate
/// recovery attempt is deduped by the engine instead of producing a second
/// `cancelled`/`rejected` entry.
pub fn engine_cancel_key(order: &Order, ledger_intent: OrderId) -> String {
    let side = match order.side {
        matchengine_raft::order_book::OrderSide::Buy => "buy",
        matchengine_raft::order_book::OrderSide::Sell => "sell",
    };
    format!(
        "cancel:{ledger_intent}:{side}:{}:{}",
        order.price.raw(),
        order.sequence
    )
}

/// Deterministic engine amend key shared by the inline BFF dispatcher and the
/// standalone outbox dispatcher. The requested terms are part of the hash so a
/// corrected retry after a stale-price rejection is a new request, while an
/// identical retry still dedupes.
pub fn engine_amend_key(
    order: &Order,
    ledger_intent: OrderId,
    previous_open_volume: Fixed,
    new_price: Option<Fixed>,
    new_volume: Option<Fixed>,
) -> String {
    let mut hasher = blake3::Hasher::new();
    let side: &[u8] = match order.side {
        matchengine_raft::order_book::OrderSide::Buy => b"buy",
        matchengine_raft::order_book::OrderSide::Sell => b"sell",
    };
    hasher.update(side);
    hasher.update(&order.price.raw().to_le_bytes());
    hasher.update(&order.sequence.to_le_bytes());
    hasher.update(&ledger_intent.to_le_bytes());
    // The order can be reduced in place at the same price/sequence and then
    // amended back to a previously requested size. Include the current open
    // volume so that transition is a new engine amendment instead of a hit on
    // an older dedupe record (which would leave the ledger's pending amend
    // unconfirmed and block a queued cancel indefinitely).
    hasher.update(&previous_open_volume.raw().to_le_bytes());
    if let Some(price) = new_price {
        hasher.update(&price.raw().to_le_bytes());
    }
    if let Some(volume) = new_volume {
        hasher.update(&volume.raw().to_le_bytes());
    }
    format!("amend:{}:{}", order.sequence, hasher.finalize().to_hex())
}

/// Side of the order the intent belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderSide {
    Buy,
    Sell,
}

impl OrderSide {
    pub const fn opposite(self) -> Self {
        match self {
            Self::Buy => Self::Sell,
            Self::Sell => Self::Buy,
        }
    }
}

/// Lifecycle state of an order intent.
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
            Self::Filled | Self::Cancelled | Self::Rejected | Self::Expired
        )
    }

    /// Stable lowercase label for the status API and logs.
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

/// Pending amend terms. `new_volume` is the new open (unfilled) volume, matching
/// the engine's amend semantics; the intent's total volume becomes
/// `filled_volume + new_volume` on confirmation. The hold delta is reserved
/// before the engine call; a decrease is only released after confirmation.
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

/// Durable order intent. `client_key` is the ledger-scoped idempotency key;
/// `id` is the opaque order id returned to the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderIntent {
    pub id: OrderId,
    pub client_key: ClientKey,
    pub user: UserId,
    pub target: TargetId,
    pub side: OrderSide,
    pub base_asset: AssetId,
    pub quote_asset: AssetId,
    pub price: Fixed,
    pub volume: Fixed,
    pub filled_volume: Fixed,
    /// Immutable terms of the original `PlaceIntent`, used for idempotent
    /// replay after fills or amendments have changed the live intent.
    pub placement_price: Fixed,
    pub placement_volume: Fixed,
    pub placement_hold_amount: Fixed,
    pub hold_id: HoldId,
    pub hold_asset: AssetId,
    pub hold_amount: Fixed,
    pub state: OrderState,
    pub cancel_pending: bool,
    pub engine_id: Option<u64>,
    pub engine_sequence: Option<u64>,
    pub pending_amend: Option<PendingAmend>,
    /// Complete engine order payload, used by the recovery dispatcher.
    pub engine_order: Order,
    pub created_seq: u64,
    pub updated_seq: u64,
}

impl OrderIntent {
    pub fn open_volume(&self) -> Fixed {
        Fixed::from_raw(self.volume.raw() - self.filled_volume.raw())
    }
}

/// Compact order projection for engine/ledger reconciliation. It intentionally
/// omits the full engine payload; the report only needs identity, terms and the
/// current hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcileOrder {
    pub id: OrderId,
    pub target: TargetId,
    pub user: UserId,
    pub side: OrderSide,
    pub price: Fixed,
    pub volume: Fixed,
    pub filled_volume: Fixed,
    pub hold_id: HoldId,
    pub hold_amount: Fixed,
    pub hold_remaining: Fixed,
    pub stop_price: Fixed,
    pub state: OrderState,
    pub engine_id: Option<u64>,
    pub engine_sequence: Option<u64>,
    pub created_seq: u64,
    pub updated_seq: u64,
}

impl ReconcileOrder {
    pub fn open_volume(&self) -> Fixed {
        Fixed::from_raw(self.volume.raw() - self.filled_volume.raw())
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
    /// The dispatcher refused to retry a record that outlived the safe engine
    /// dedupe window. The order becomes `Unknown`; the hold is retained until an
    /// operator reconciles the engine sequence.
    Quarantined,
}

impl OutboxState {
    /// Stable lowercase label for the status API and logs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Done => "done",
            Self::Dead => "dead",
            Self::Quarantined => "quarantined",
        }
    }
}

/// Durable external-dispatch record. The dispatcher claims Pending records and
/// appends Bind/Cancel/Confirm/Reject commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxRecord {
    pub order_id: OrderId,
    pub kind: OutboxKind,
    pub state: OutboxState,
    pub attempts: u32,
    /// Ledger sequence at which the record was appended; dispatch order.
    pub seq: u64,
}

/// Query view of an order intent and its outbox records.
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

/// One order predicate watched by the additive `WaitOrders` RPC. `kind`
/// selects the completion predicate: Submit waits for the intake/outbox
/// outcome, Cancel for a settled cancel and Amend for a settled amend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitOrder {
    pub order_id: OrderId,
    pub kind: OutboxKind,
    pub wait_ms: u64,
}

/// Which side of the pair a fee is charged in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum FeeLeg {
    Base,
    Quote,
}

/// The engine event kinds the ledger needs to mirror.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EngineEventKind {
    Fill,
    Rested,
    Cancelled,
    Triggered,
    Expired,
    Rejected,
    Amended,
}

/// Compact engine event carried into the ledger state machine.
///
/// The ingestor converts an engine `MatchEvent` into this fixed-width record
/// after validating that every field the ledger needs is exact. Keeping the
/// event separate from the full engine type keeps the ledger wire and snapshot
/// schema stable when the engine adds reporting-only fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineEvent {
    pub event_id: EventId,
    pub kind: EngineEventKind,
    pub order_sequence: u64,
    pub counterparty_sequence: Option<u64>,
    pub previous_sequence: Option<u64>,
    pub side: OrderSide,
    pub price: Fixed,
    pub volume: Fixed,
    pub notional: Fixed,
    pub taker_fee: Fixed,
    pub taker_fee_leg: FeeLeg,
    pub maker_fee: Fixed,
    pub maker_fee_leg: FeeLeg,
}

/// Which side of an engine fill a routed posting belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PostingRole {
    Taker,
    Maker,
}

/// One shard's side of a routed engine event. Same-shard fills stay atomic via
/// `ApplyEngineEvents`; a cross-shard fill becomes one posting per shard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpotPosting {
    pub event_id: EventId,
    pub kind: EngineEventKind,
    pub order_sequence: u64,
    pub counterparty_sequence: Option<u64>,
    pub previous_sequence: Option<u64>,
    /// Taker side of the engine event; a maker posting's local order is the
    /// opposite side.
    pub side: OrderSide,
    pub price: Fixed,
    pub volume: Fixed,
    pub notional: Fixed,
    /// Fee charged to this shard's local user.
    pub fee: Fixed,
    pub fee_leg: FeeLeg,
    pub role: PostingRole,
}

/// One direct settlement instruction for `SettleBatch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FillInstruction {
    pub event: FillKey,
    pub taker_order: OrderId,
    pub maker_order: OrderId,
    pub price: Fixed,
    pub volume: Fixed,
    pub notional: Fixed,
    pub taker_fee: Fixed,
    pub taker_fee_asset: AssetId,
    pub maker_fee: Fixed,
    pub maker_fee_asset: AssetId,
}

/// A command applied by the ledger Raft state machine.
///
/// This is the replicated value; HTTP/gRPC request types are separate and are
/// validated before a command is proposed. Ordinary variants are fixed-width
/// and allocation-free; the enum is `Clone` rather than `Copy` because the
/// `SettleBatch` and `ApplyEngineEvents` variants carry one `Vec`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
pub enum LedgerCommand {
    /// A no-op used by tests and administrative barriers.
    Noop,
    /// Atomic reserve + order intent + submit-outbox record.
    PlaceIntent {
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
        /// Complete engine order payload for the idempotent outbox dispatcher.
        engine_order: Order,
    },
    /// Record a cancel request. The hold is not released until the engine
    /// confirms the terminal event.
    CancelIntent { order_id: OrderId },
    /// Reserve any hold increase and record an amend intent. A decrease is
    /// released by `ConfirmAmend`.
    AmendIntent {
        order_id: OrderId,
        new_price: Fixed,
        new_volume: Fixed,
        new_hold_amount: Fixed,
    },
    /// Bind the engine sequence after a successful submit.
    BindOrder {
        order_id: OrderId,
        engine_id: u64,
        engine_sequence: u64,
    },
    /// Engine rejected the order; release the full remaining hold.
    RejectOrder { order_id: OrderId },
    /// Engine confirmed cancellation/expiry; release the remainder.
    CancelOrder { order_id: OrderId },
    /// Engine confirmed expiry; release the remainder.
    ExpireOrder { order_id: OrderId },
    /// Engine confirmed an amend; apply the new terms and release a decrease.
    ConfirmAmend { order_id: OrderId },
    /// Engine rejected an amend; release the reserved increase.
    RejectAmend { order_id: OrderId },
    /// Settle one engine fill for both sides. `event` is the engine's
    /// `(engine_id, log_index, ordinal)` and is the idempotency key.
    SettleFill {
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
    },
    /// Apply several fill instructions atomically under one settlement id.
    SettleBatch {
        settlement_id: SettlementId,
        fills: Vec<FillInstruction>,
    },
    /// Apply ordered engine events for one target. The state machine resolves
    /// engine sequences to ledger orders and advances the replicated cursor
    /// only when every event applies.
    ApplyEngineEvents {
        target: TargetId,
        engine_id: u64,
        events: Vec<EngineEvent>,
    },
    /// Credit a user from the external boundary.
    Deposit {
        user: UserId,
        asset: AssetId,
        amount: Fixed,
        external_ref: ExternalRef,
    },
    /// Debit a user into the external boundary.
    Withdraw {
        user: UserId,
        asset: AssetId,
        amount: Fixed,
        external_ref: ExternalRef,
    },
    /// Move spendable funds into a hold for an order or withdrawal.
    Reserve {
        hold_id: HoldId,
        user: UserId,
        asset: AssetId,
        amount: Fixed,
    },
    /// Release part or all of a hold back to spendable funds.
    Release { hold_id: HoldId, amount: Fixed },
    /// Move spendable funds between two users (settlement primitive).
    Transfer {
        from: UserId,
        to: UserId,
        asset: AssetId,
        amount: Fixed,
    },
    /// Bind several engine sequences in one Raft entry. Used by the
    /// order-system batch endpoint; each bind is idempotent.
    BindOrders {
        engine_id: u64,
        binds: Vec<(OrderId, u64)>,
    },
    /// Record the engine sequence and finish an order in one Raft entry. Used
    /// when a no-fill market/IOC terminal event may race the bind; the order
    /// keeps its engine sequence for audit and reconciliation.
    BindAndFinish {
        order_id: OrderId,
        engine_id: u64,
        engine_sequence: u64,
        state: OrderState,
    },
    /// Stop retrying an outbox record that outlived the safe engine dedupe
    /// window. The order becomes `Unknown`; the hold is retained for operator
    /// reconciliation.
    QuarantineOutbox {
        order_id: OrderId,
        kind: OutboxKind,
        reason: String,
    },
    /// Gate one engine target. Close-only rejects new `PlaceIntent` and
    /// `AmendIntent` while leaving `CancelIntent` available; the ingestor sets
    /// it when its cursor falls outside the engine event window.
    SetTargetStatus {
        target: TargetId,
        close_only: bool,
        reason: String,
    },
    /// Claim up to `limit` pending outbox records for one dispatcher. This is a
    /// replicated write: the lease lives in the ledger state and survives
    /// leader change/restart until its expiry.
    ClaimOutbox {
        worker: u64,
        now_ms: u64,
        lease_ms: u64,
        limit: u32,
        targets: Vec<TargetId>,
    },
    /// Apply several independent commands in one Raft entry (one WAL append
    /// and fsync). The API server's submit coalescer builds this from
    /// concurrent `Submit` calls; every sub-command keeps its own state
    /// sequence and response, so the batch is only a storage/transport
    /// optimization. Nested batches are allowed but never produced.
    Batch { commands: Vec<LedgerCommand> },
    /// The dispatcher accepted the engine amend response. The pending terms
    /// stay unconfirmed until the ingestor applies the replicated `Amended`
    /// event in engine order, so a fill ordered before that event still settles
    /// against the old terms. The dispatcher's periodic reconciliation uses the
    /// engine book to finish a pending amend whose event was lost or whose
    /// idempotency key returned an older response.
    AckAmendDispatch { order_id: OrderId },
    /// `PlaceIntent` with the original client order id persisted in the
    /// ledger mapping. Appended last so existing postcard variant indices
    /// stay stable; the intent and idempotency checks are identical.
    PlaceIntentWithClientOrderId {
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
        client_order_id: String,
        engine_order: Order,
    },
    /// Apply one shard's side of routed engine events. A cross-shard fill is
    /// posted to each owning shard against its clearing account; `cursor` is
    /// the page boundary every shard advances to. Appended last so existing
    /// postcard variant indices stay stable.
    ApplySpotPostings {
        target: TargetId,
        engine_id: u64,
        cursor: EventId,
        postings: Vec<SpotPosting>,
    },
    /// Replay the original bridge debit decision even if the balance has changed.
    /// Appended to preserve the postcard indices of existing commands.
    BridgeWithdraw {
        user: UserId,
        asset: AssetId,
        amount: Fixed,
        external_ref: ExternalRef,
    },
    /// Complete a pending amend from an engine-state reconciliation. Unlike
    /// `ConfirmAmend`, this atomically applies the pending terms and binds the
    /// engine sequence observed for the resting order. Appended last so
    /// existing postcard variant indices stay stable.
    ReconcileAmend {
        order_id: OrderId,
        engine_id: u64,
        engine_sequence: u64,
    },
    /// Create a grid strategy in this product ledger. Immediate grids fund and
    /// activate atomically; triggered grids arm without moving funds.
    /// Appended last so existing postcard variant indices stay stable.
    CreateGrid {
        client_strategy_id: String,
        user: UserId,
        target: TargetId,
        /// Engine configured symbol id for the target's symbol.
        symbol_id: u32,
        params: crate::grid::GridParams,
        risk: crate::grid::GridRisk,
        reference_price: Option<Fixed>,
        trigger: Option<crate::grid::GridTrigger>,
        created_ts_ms: u64,
    },
    /// Fence an active/armed/paused grid (`target`: 0 none, 1 pause, 2 stop, 3 close).
    FenceGrid {
        user: UserId,
        strategy_id: u64,
        fence_target: u8,
        reason: u8,
        client_command_id: String,
    },
    /// Resume a safely drained paused grid.
    ResumeGrid {
        user: UserId,
        strategy_id: u64,
        client_command_id: String,
    },
    /// Evidence-bearing observer decision (`kind`: 0 start, 1 TP, 2 SL, 3 range).
    ApplyGridObservation {
        user: UserId,
        strategy_id: u64,
        decision_id: u64,
        epoch: u64,
        revision: u64,
        kind: u8,
        price: Fixed,
        source: u8,
    },
    /// Idempotent live parent↔strategy transfer (`direction`: 0 add, 1 take).
    TransferStrategyFund {
        user: UserId,
        strategy_id: u64,
        direction: u8,
        asset: AssetId,
        amount: Fixed,
        client_transfer_id: String,
        expected_revision: Option<u64>,
    },
    /// Replicated operator policy and kill switch.
    SetGridPolicy {
        enabled: bool,
        max_grids_per_user: u32,
        max_children_per_grid: u32,
        max_active_grids: u32,
    },
    /// Operator/product fence for all grids on one target.
    PauseAllGrids { target: TargetId, fence: bool },
    /// Replicated grid admission controls (#69c): concentration caps,
    /// per-symbol/order-count budgets, traffic-class reservation and entry
    /// kill switch. Appended after `PauseAllGrids` for postcard stability.
    SetGridAdmissionPolicy {
        enabled: bool,
        max_grids_per_user: u32,
        max_children_per_grid: u32,
        max_active_grids: u32,
        max_grids_per_symbol: u32,
        max_same_fingerprint: u32,
        max_trigger_bucket: u32,
        max_tp_sl_bucket: u32,
        price_bucket_ticks: u32,
        max_grid_children_per_user: u32,
        max_grid_children_per_symbol: u32,
        reserved_risk_slots: u32,
        entries_enabled: bool,
    },
    /// Observation decision with a bounded human/audit evidence string.
    ApplyGridObservationWithEvidence {
        user: UserId,
        strategy_id: u64,
        decision_id: u64,
        epoch: u64,
        revision: u64,
        kind: u8,
        price: Fixed,
        source: u8,
        evidence: String,
    },
    /// Revisioned update of the mutable risk fields (`take_profit`,
    /// `stop_loss`, `range_action`) while an armed/active grid is not fenced.
    /// `None` leaves a field unchanged, `Some(None)` clears it. Appended last
    /// so existing postcard command indices stay stable.
    UpdateGridRisk {
        user: UserId,
        strategy_id: u64,
        take_profit: Option<Option<i128>>,
        stop_loss: Option<Option<i128>>,
        range_action: Option<Option<u8>>,
        expected_revision: u64,
    },
    /// Deterministic repair of child-order bookkeeping after a missed
    /// terminal event or legacy allocator state. Recomputes the working-child
    /// count and cancelled quantity from retained child orders, advances the
    /// child-slice allocator beyond retained children, removes legacy dormant
    /// marks from managed pre-submit cancellations, fences an active grid
    /// below its non-dormant child count, completes an already-draining grid
    /// where possible, and acknowledges a resolved child-missing pause so it
    /// can be resumed.
    /// Appended last so existing postcard command indices stay stable.
    ReconcileGridChildren { user: UserId, strategy_id: u64 },
}

/// Replicated close-only gate for one engine target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetStatus {
    pub close_only: bool,
    pub reason: String,
    pub updated_seq: u64,
}

/// Compact error code. The message is intentionally not in the replicated
/// response; operators/logs can map the code without paying for a `String` on
/// every command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LedgerErrorCode {
    InvalidAmount,
    InsufficientFunds,
    HoldAlreadyExists,
    HoldNotFound,
    InsufficientHold,
    SameAccount,
    DuplicateExternalRef,
    OrderNotFound,
    OrderTerminal,
    OrderAlreadyExists,
    DuplicateClientKey,
    AmendPending,
    NoPendingAmend,
    InvalidState,
    DuplicateEvent,
    FillExceedsOrder,
    InvalidFill,
    EmptyBatch,
    BatchTooLarge,
    DuplicateSettlement,
    UnknownSequence,
    SequenceAlreadyBound,
    EventOutOfOrder,
    CursorExpired,
    MatchDataUnavailable,
    /// Legacy engine-event mismatch. No longer emitted: a superseded amend
    /// event is treated as already applied (#45g).
    AmendMismatch,
    TargetClosed,
    GridDisabled,
    GridLimit,
    GridInvalid,
    GridState,
    GridCrowding,
    GridManagedOrder,
}

impl LedgerErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidAmount => "invalid_amount",
            Self::InsufficientFunds => "insufficient_funds",
            Self::HoldAlreadyExists => "hold_already_exists",
            Self::HoldNotFound => "hold_not_found",
            Self::InsufficientHold => "insufficient_hold",
            Self::SameAccount => "same_account",
            Self::DuplicateExternalRef => "duplicate_external_ref",
            Self::OrderNotFound => "order_not_found",
            Self::OrderTerminal => "order_terminal",
            Self::OrderAlreadyExists => "order_already_exists",
            Self::DuplicateClientKey => "duplicate_client_key",
            Self::AmendPending => "amend_pending",
            Self::NoPendingAmend => "no_pending_amend",
            Self::InvalidState => "invalid_state",
            Self::DuplicateEvent => "duplicate_event",
            Self::FillExceedsOrder => "fill_exceeds_order",
            Self::InvalidFill => "invalid_fill",
            Self::EmptyBatch => "empty_batch",
            Self::BatchTooLarge => "batch_too_large",
            Self::DuplicateSettlement => "duplicate_settlement",
            Self::UnknownSequence => "unknown_sequence",
            Self::SequenceAlreadyBound => "sequence_already_bound",
            Self::EventOutOfOrder => "event_out_of_order",
            Self::CursorExpired => "cursor_expired",
            Self::MatchDataUnavailable => "match_data_unavailable",
            Self::AmendMismatch => "amend_mismatch",
            Self::TargetClosed => "target_closed",
            Self::GridDisabled => "grid_disabled",
            Self::GridLimit => "grid_limit",
            Self::GridInvalid => "grid_invalid",
            Self::GridState => "grid_state",
            Self::GridCrowding => "grid_crowding",
            Self::GridManagedOrder => "grid_managed_order",
        }
    }
}

/// A successful state-machine result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerResponse {
    pub seq: u64,
    pub outcome: LedgerOutcome,
    /// Claimed records for `OutboxClaimed`; empty for every other outcome.
    pub records: Vec<OutboxRecord>,
    /// Per-command responses for `LedgerCommand::Batch`; empty otherwise.
    #[serde(default)]
    pub batch: Vec<LedgerResponse>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LedgerOutcome {
    Applied {
        available: Fixed,
        held: Fixed,
    },
    Rejected {
        code: LedgerErrorCode,
    },
    Intent {
        order_id: OrderId,
        hold_id: HoldId,
        state: OrderState,
        available: Fixed,
        held: Fixed,
    },
    Settled {
        taker_order: OrderId,
        maker_order: OrderId,
        taker_state: OrderState,
        maker_state: OrderState,
        taker_filled: Fixed,
        maker_filled: Fixed,
    },
    BatchSettled {
        settlement_id: SettlementId,
        applied: u32,
    },
    Ingested {
        applied: u32,
        skipped: u32,
        cursor: EventId,
    },
    Empty,
    TargetStatus {
        target: TargetId,
        close_only: bool,
    },
    OutboxClaimed,
    /// One Raft entry carried `applied` sub-commands; `LedgerResponse.batch`
    /// holds their individual responses in order.
    Batch {
        applied: u32,
    },
    /// One shard's side of a routed engine page applied (or skipped as a
    /// duplicate) and advanced its per-target cursor. Appended last so
    /// existing postcard variant indices stay stable.
    PostingsIngested {
        applied: u32,
        skipped: u32,
        cursor: EventId,
    },
    /// A grid command committed: strategy id, revision and ledger sequence.
    Grid {
        strategy_id: u64,
        revision: u64,
    },
}

impl LedgerResponse {
    pub const fn none() -> Self {
        Self {
            seq: 0,
            outcome: LedgerOutcome::Empty,
            records: Vec::new(),
            batch: Vec::new(),
        }
    }

    pub const fn is_ok(&self) -> bool {
        matches!(
            self.outcome,
            LedgerOutcome::Applied { .. }
                | LedgerOutcome::Intent { .. }
                | LedgerOutcome::Settled { .. }
                | LedgerOutcome::BatchSettled { .. }
                | LedgerOutcome::Ingested { .. }
                | LedgerOutcome::PostingsIngested { .. }
                | LedgerOutcome::TargetStatus { .. }
                | LedgerOutcome::OutboxClaimed
                | LedgerOutcome::Batch { .. }
                | LedgerOutcome::Empty
                | LedgerOutcome::Grid { .. }
        )
    }
}

impl std::fmt::Display for LedgerCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Noop => f.write_str("noop"),
            Self::PlaceIntent { order_id, user, .. } => {
                write!(f, "place_intent(order={order_id},user={user})")
            }
            Self::PlaceIntentWithClientOrderId {
                order_id,
                user,
                client_order_id,
                ..
            } => write!(
                f,
                "place_intent(order={order_id},user={user},client_order_id={client_order_id})"
            ),
            Self::CancelIntent { order_id } => write!(f, "cancel_intent(order={order_id})"),
            Self::AmendIntent { order_id, .. } => write!(f, "amend_intent(order={order_id})"),
            Self::BindOrder { order_id, .. } => write!(f, "bind_order(order={order_id})"),
            Self::RejectOrder { order_id } => write!(f, "reject_order(order={order_id})"),
            Self::CancelOrder { order_id } => write!(f, "cancel_order(order={order_id})"),
            Self::ExpireOrder { order_id } => write!(f, "expire_order(order={order_id})"),
            Self::ConfirmAmend { order_id } => write!(f, "confirm_amend(order={order_id})"),
            Self::RejectAmend { order_id } => write!(f, "reject_amend(order={order_id})"),
            Self::SettleFill {
                event,
                taker_order,
                maker_order,
                ..
            } => write!(
                f,
                "settle_fill(event={event:?},taker={taker_order},maker={maker_order})"
            ),
            Self::SettleBatch {
                settlement_id,
                fills,
            } => write!(
                f,
                "settle_batch(settlement={settlement_id},fills={})",
                fills.len()
            ),
            Self::ApplyEngineEvents {
                target,
                engine_id,
                events,
            } => write!(
                f,
                "apply_engine_events(target={target},engine={engine_id},events={})",
                events.len()
            ),
            Self::Deposit { user, asset, .. } => {
                write!(f, "deposit(user={user},asset={asset})")
            }
            Self::Withdraw { user, asset, .. } => {
                write!(f, "withdraw(user={user},asset={asset})")
            }
            Self::BridgeWithdraw { user, asset, .. } => {
                write!(f, "bridge_withdraw(user={user},asset={asset})")
            }
            Self::Reserve {
                hold_id,
                user,
                asset,
                ..
            } => {
                write!(f, "reserve(hold={hold_id},user={user},asset={asset})")
            }
            Self::Release { hold_id, .. } => write!(f, "release(hold={hold_id})"),
            Self::Transfer {
                from, to, asset, ..
            } => {
                write!(f, "transfer(from={from},to={to},asset={asset})")
            }
            Self::BindOrders { binds, .. } => {
                write!(f, "bind_orders(count={})", binds.len())
            }
            Self::BindAndFinish {
                order_id, state, ..
            } => write!(
                f,
                "bind_and_finish(order={order_id},state={})",
                state.as_str()
            ),
            Self::QuarantineOutbox { order_id, kind, .. } => {
                write!(f, "quarantine_outbox(order={order_id},kind={kind:?})")
            }
            Self::SetTargetStatus {
                target, close_only, ..
            } => write!(
                f,
                "set_target_status(target={target},close_only={close_only})"
            ),
            Self::ClaimOutbox {
                worker,
                limit,
                targets,
                ..
            } => write!(
                f,
                "claim_outbox(worker={worker},limit={limit},targets={})",
                targets.len()
            ),
            Self::Batch { commands } => write!(f, "batch(commands={})", commands.len()),
            Self::AckAmendDispatch { order_id } => {
                write!(f, "ack_amend_dispatch(order={order_id})")
            }
            Self::ReconcileAmend {
                order_id,
                engine_id,
                engine_sequence,
            } => write!(
                f,
                "reconcile_amend(order={order_id},engine={engine_id},sequence={engine_sequence})"
            ),
            Self::ApplySpotPostings {
                target,
                engine_id,
                postings,
                ..
            } => write!(
                f,
                "apply_spot_postings(target={target},engine={engine_id},postings={})",
                postings.len()
            ),
            Self::CreateGrid {
                client_strategy_id,
                user,
                target,
                ..
            } => write!(
                f,
                "create_grid(client={client_strategy_id},user={user},target={target})"
            ),
            Self::FenceGrid {
                strategy_id,
                fence_target,
                reason,
                ..
            } => write!(
                f,
                "fence_grid(strategy={strategy_id},target={fence_target},reason={reason})"
            ),
            Self::ResumeGrid { strategy_id, .. } => {
                write!(f, "resume_grid(strategy={strategy_id})")
            }
            Self::ApplyGridObservation {
                strategy_id,
                decision_id,
                epoch,
                ..
            } => write!(
                f,
                "grid_observation(strategy={strategy_id},decision={decision_id},epoch={epoch})"
            ),
            Self::TransferStrategyFund {
                strategy_id,
                direction,
                asset,
                amount,
                ..
            } => write!(
                f,
                "transfer_strategy_fund(strategy={strategy_id},direction={direction},asset={asset},amount={})",
                amount.raw()
            ),
            Self::SetGridPolicy { enabled, .. } => {
                write!(f, "set_grid_policy(enabled={enabled})")
            }
            Self::PauseAllGrids { target, fence } => {
                write!(f, "pause_all_grids(target={target},fence={fence})")
            }
            Self::SetGridAdmissionPolicy { enabled, .. } => {
                write!(f, "set_grid_admission_policy(enabled={enabled})")
            }
            Self::ApplyGridObservationWithEvidence {
                strategy_id,
                decision_id,
                epoch,
                ..
            } => write!(
                f,
                "grid_observation(strategy={strategy_id},decision={decision_id},epoch={epoch})"
            ),
            Self::UpdateGridRisk {
                strategy_id,
                expected_revision,
                ..
            } => write!(
                f,
                "update_grid_risk(strategy={strategy_id},revision={expected_revision})"
            ),
            Self::ReconcileGridChildren { strategy_id, .. } => {
                write!(f, "reconcile_grid_children(strategy={strategy_id})")
            }
        }
    }
}

impl std::fmt::Display for LedgerResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.outcome {
            LedgerOutcome::Applied { available, held } => {
                write!(
                    f,
                    "applied(seq={},available={available:?},held={held:?})",
                    self.seq
                )
            }
            LedgerOutcome::Rejected { code } => {
                write!(f, "rejected(seq={},code={})", self.seq, code.as_str())
            }
            LedgerOutcome::Intent {
                order_id,
                hold_id,
                state,
                available,
                held,
            } => write!(
                f,
                "intent(seq={},order={order_id},hold={hold_id},state={state:?},available={available:?},held={held:?})",
                self.seq
            ),
            LedgerOutcome::Settled {
                taker_order,
                maker_order,
                taker_state,
                maker_state,
                taker_filled,
                maker_filled,
            } => write!(
                f,
                "settled(seq={},taker={taker_order},maker={maker_order},taker_state={taker_state:?},maker_state={maker_state:?},taker_filled={taker_filled:?},maker_filled={maker_filled:?})",
                self.seq
            ),
            LedgerOutcome::BatchSettled {
                settlement_id,
                applied,
            } => write!(
                f,
                "batch_settled(seq={},settlement={settlement_id},applied={applied})",
                self.seq
            ),
            LedgerOutcome::Ingested {
                applied,
                skipped,
                cursor,
            } => write!(
                f,
                "ingested(seq={},applied={applied},skipped={skipped},cursor={}:{})",
                self.seq, cursor.log_index, cursor.ordinal
            ),
            LedgerOutcome::PostingsIngested {
                applied,
                skipped,
                cursor,
            } => write!(
                f,
                "postings_ingested(seq={},applied={applied},skipped={skipped},cursor={}:{})",
                self.seq, cursor.log_index, cursor.ordinal
            ),
            LedgerOutcome::Empty => write!(f, "empty(seq={})", self.seq),
            LedgerOutcome::TargetStatus { target, close_only } => write!(
                f,
                "target_status(seq={},target={target},close_only={close_only})",
                self.seq
            ),
            LedgerOutcome::OutboxClaimed => {
                write!(
                    f,
                    "outbox_claimed(seq={},records={})",
                    self.seq,
                    self.records.len()
                )
            }
            LedgerOutcome::Batch { applied } => {
                write!(f, "batch(seq={},applied={applied})", self.seq)
            }
            LedgerOutcome::Grid {
                strategy_id,
                revision,
            } => write!(
                f,
                "grid(seq={},strategy={strategy_id},revision={revision})",
                self.seq
            ),
        }
    }
}

/// Account view returned by the internal query API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountView {
    pub available: Fixed,
    pub held: Fixed,
    pub seq: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use matchengine_raft::order_book::OrderSide;

    #[test]
    fn engine_keys_are_stable_and_term_sensitive() {
        let mut order = Order::new(OrderSide::Sell, Fixed::from_units(100), Fixed::ZERO, 7);
        order.sequence = 7;

        let cancel = engine_cancel_key(&order, 42);
        assert_eq!(cancel, engine_cancel_key(&order, 42));
        assert_eq!(cancel, format!("cancel:42:sell:{}:7", order.price.raw()));
        assert_ne!(cancel, engine_cancel_key(&order, 43));
        let mut buy = order;
        buy.side = OrderSide::Buy;
        assert_ne!(cancel, engine_cancel_key(&buy, 42));

        let previous = Fixed::from_units(1);
        let amend = engine_amend_key(&order, 42, previous, Some(Fixed::from_units(101)), None);
        assert_eq!(
            amend,
            engine_amend_key(&order, 42, previous, Some(Fixed::from_units(101)), None)
        );
        assert_ne!(
            amend,
            engine_amend_key(
                &order,
                42,
                Fixed::from_units(2),
                Some(Fixed::from_units(101)),
                None
            ),
            "a different previous open volume is a distinct amendment"
        );
        assert_ne!(
            amend,
            engine_amend_key(&order, 42, previous, Some(Fixed::from_units(102)), None)
        );
        assert_ne!(
            amend,
            engine_amend_key(
                &order,
                42,
                previous,
                Some(Fixed::from_units(101)),
                Some(Fixed::from_units(1))
            )
        );
        assert_ne!(
            amend,
            engine_amend_key(&order, 43, previous, Some(Fixed::from_units(101)), None)
        );
    }

    #[test]
    fn appended_grid_commands_round_trip_postcard() {
        for command in [
            LedgerCommand::UpdateGridRisk {
                user: 7,
                strategy_id: 3,
                take_profit: Some(Some(1_310_000_000_000_000_000)),
                stop_loss: Some(Some(1_290_000_000_000_000_000)),
                range_action: Some(Some(1)),
                expected_revision: 9,
            },
            LedgerCommand::UpdateGridRisk {
                user: 7,
                strategy_id: 3,
                take_profit: Some(None),
                stop_loss: None,
                range_action: Some(None),
                expected_revision: 10,
            },
            LedgerCommand::ReconcileGridChildren {
                user: 7,
                strategy_id: 3,
            },
        ] {
            let bytes = postcard::to_allocvec(&command).unwrap();
            assert_eq!(
                postcard::from_bytes::<LedgerCommand>(&bytes).unwrap(),
                command
            );
        }
    }
}
