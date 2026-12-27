//! Replicated options-ledger commands, state views and wire types.
//!
//! The options ledger is a separate Raft group and release train from the spot
//! and perpetual ledgers. It shares their compact wire style (integer ids,
//! 18-scale `Fixed`, postcard command bodies) but not their schema: one
//! contract is a European, cash-settled option series, and the ledger is the
//! authority for premium, collateral, positions, intents/outbox and the
//! expiry-settlement record.
//!
//! V1 scope: one underlying per ledger (QQQ/USD is the reference), one signed
//! position per user/contract (long positive, short negative), premium paid or
//! received in the quote asset, stress-based short margin, and deterministic
//! cash settlement at expiry. Pricing, IV and stress values arrive from the
//! off-ledger `options-risk` service as a replicated checkpoint; `apply` never
//! performs Black-Scholes.

use std::collections::BTreeMap;
use std::sync::Arc;

use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use serde::Deserialize;
use serde::Serialize;

pub type UserId = u64;
pub type AssetId = u32;
pub type ContractId = u32;
pub type UnderlyingId = u32;
pub type TargetId = u64;
pub type OrderId = u128;
pub type ClientKey = u128;
pub type HoldId = u128;
pub type TransferId = u128;
pub type DecisionId = u128;
pub type FillKey = (TargetId, u64, u32);

/// JSON-safe 128-bit id. `serde_json` cannot represent the full u128 range as
/// a number, so human-readable formats use a decimal string while postcard
/// (the replicated wire/snapshot format) keeps the compact integer.
fn serialize_u128<S>(value: &u128, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    if serializer.is_human_readable() {
        serializer.serialize_str(&value.to_string())
    } else {
        value.serialize(serializer)
    }
}

fn deserialize_u128<'de, D>(deserializer: D) -> Result<u128, D::Error>
where
    D: serde::Deserializer<'de>,
{
    if !deserializer.is_human_readable() {
        return u128::deserialize(deserializer);
    }
    struct IdVisitor;
    impl serde::de::Visitor<'_> for IdVisitor {
        type Value = u128;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a decimal id string or integer")
        }

        fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<u128, E> {
            value.parse().map_err(E::custom)
        }

        fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<u128, E> {
            Ok(u128::from(value))
        }

        fn visit_u128<E: serde::de::Error>(self, value: u128) -> Result<u128, E> {
            Ok(value)
        }
    }
    deserializer.deserialize_any(IdVisitor)
}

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

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Buy => "buy",
            Self::Sell => "sell",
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
pub enum OptionRight {
    Call,
    Put,
}

impl OptionRight {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Call => "call",
            Self::Put => "put",
        }
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub enum ExerciseStyle {
    #[default]
    European,
}

impl ExerciseStyle {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::European => "european",
        }
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub enum SettlementStyle {
    #[default]
    Cash,
}

impl SettlementStyle {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cash => "cash",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ContractStatus {
    Draft,
    Listed,
    Trading,
    CloseOnly,
    ExpiryHalt,
    Settling,
    Settled,
    Delisted,
}

impl ContractStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Listed => "listed",
            Self::Trading => "trading",
            Self::CloseOnly => "close_only",
            Self::ExpiryHalt => "expiry_halt",
            Self::Settling => "settling",
            Self::Settled => "settled",
            Self::Delisted => "delisted",
        }
    }

    /// Risk-increasing entries are allowed only while the contract trades.
    pub const fn accepts_new_risk(self) -> bool {
        matches!(self, Self::Trading)
    }

    /// Cancel/reduce paths remain available through the expiry halt. Once
    /// settlement starts (`Settling`) the ledger owns every position and new
    /// orders are refused; otherwise a late reduce-only fill could race the
    /// settlement pages and reopen or strand a position.
    pub const fn accepts_reduction(self) -> bool {
        matches!(self, Self::Trading | Self::CloseOnly | Self::ExpiryHalt)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarginTier {
    pub max_notional: Fixed,
    pub max_leverage: u32,
    pub maintenance_margin_rate: Fixed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionContractSpec {
    pub contract_id: ContractId,
    /// Engine target that matches this contract.
    pub target: TargetId,
    /// Engine symbol id for the target process.
    pub symbol_id: u32,
    pub underlying_id: UnderlyingId,
    /// Contract multiplier in underlying base units (QQQ: 100 shares).
    pub contract_multiplier: Fixed,
    pub quote_asset: AssetId,
    /// Premium and settlement are paid in this asset (USD for QQQ/USD).
    pub settlement_asset: AssetId,
    pub premium_asset: AssetId,
    pub expiry_ts: u64,
    pub last_trade_ts: u64,
    pub settlement_ts: u64,
    pub strike: Fixed,
    pub right: OptionRight,
    pub exercise_style: ExerciseStyle,
    pub settlement_style: SettlementStyle,
    pub price_tick: Fixed,
    pub qty_step: Fixed,
    pub min_order: Fixed,
    pub max_order: Fixed,
    pub max_position: Fixed,
    pub max_exercise: Fixed,
    pub status: ContractStatus,
    /// Auto-exercise in-the-money longs at expiry.
    pub auto_exercise: bool,
    pub price_band_bps: u32,
    pub max_leverage: u32,
    pub margin_tiers: Vec<MarginTier>,
    pub maker_fee_rate: Fixed,
    pub taker_fee_rate: Fixed,
    pub exercise_fee_rate: Fixed,
    pub settlement_fee_rate: Fixed,
    pub insurance_pool: u32,
}

impl OptionContractSpec {
    pub fn validate(&self) -> Result<(), OptionErrorCode> {
        if self.contract_id == 0
            || self.contract_multiplier <= Fixed::ZERO
            || self.strike <= Fixed::ZERO
            || self.price_tick <= Fixed::ZERO
            || self.qty_step <= Fixed::ZERO
            || self.max_leverage == 0
            || self.max_order <= Fixed::ZERO
            || self.max_order > self.max_position
            || self.max_position <= Fixed::ZERO
            || self.expiry_ts == 0
            || self.last_trade_ts == 0
            || self.settlement_ts == 0
            || self.last_trade_ts > self.expiry_ts
            || self.expiry_ts > self.settlement_ts
            || self.quote_asset == 0
            || self.premium_asset == 0
            || self.settlement_asset == 0
            || self.insurance_pool == 0
        {
            return Err(OptionErrorCode::InvalidContract);
        }
        if self.margin_tiers.iter().any(|tier| {
            tier.max_notional <= Fixed::ZERO
                || tier.max_leverage == 0
                || tier.maintenance_margin_rate < Fixed::ZERO
        }) {
            return Err(OptionErrorCode::InvalidContract);
        }
        Ok(())
    }

    /// Margin notional for `contracts`: `max(S,K) × multiplier × contracts`.
    pub fn margin_notional(&self, underlying_price: Fixed, contracts: Fixed) -> Fixed {
        underlying_price.max(self.strike) * self.contract_multiplier * contracts
    }

    /// Intrinsic value per underlying unit at a settlement price.
    pub fn intrinsic(&self, settlement_price: Fixed) -> Fixed {
        match self.right {
            OptionRight::Call => (settlement_price - self.strike).max(Fixed::ZERO),
            OptionRight::Put => (self.strike - settlement_price).max(Fixed::ZERO),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum MarginMode {
    Standard,
    MarketMaker,
}

impl MarginMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::MarketMaker => "market_maker",
        }
    }
}

/// Replicated margin policy. The scenario grid itself is evaluated by the
/// off-ledger risk service; this record fixes the floors, caps, buffers and
/// freshness limits the ledger enforces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionRiskPolicy {
    pub underlying_id: UnderlyingId,
    pub max_leverage_standard: u32,
    pub max_leverage_market_maker: u32,
    pub im_floor_rate: Fixed,
    pub mm_floor_rate: Fixed,
    pub im_buffer: Fixed,
    pub mm_buffer: Fixed,
    pub max_short_notional_per_account: Fixed,
    pub max_short_contracts_per_contract: Fixed,
    pub max_open_interest_per_contract: Fixed,
    pub close_only_health: Fixed,
    pub liquidation_health: Fixed,
    pub liquidation_penalty: Fixed,
    pub max_risk_age_ms: u64,
}

impl OptionRiskPolicy {
    pub fn validate(&self) -> Result<(), OptionErrorCode> {
        if self.underlying_id == 0
            || self.max_leverage_standard == 0
            || self.max_leverage_market_maker < self.max_leverage_standard
            || self.im_floor_rate < Fixed::ZERO
            || self.mm_floor_rate < Fixed::ZERO
            || self.mm_floor_rate > self.im_floor_rate
            || self.im_buffer < Fixed::from_units(1)
            || self.mm_buffer < Fixed::ZERO
            || self.close_only_health < self.liquidation_health
            || self.liquidation_penalty < Fixed::ZERO
            || self.liquidation_penalty > Fixed::from_units(1)
            || self.max_risk_age_ms == 0
        {
            return Err(OptionErrorCode::InvalidRiskPolicy);
        }
        Ok(())
    }

    pub fn leverage_cap(&self, mode: MarginMode) -> u32 {
        match mode {
            MarginMode::Standard => self.max_leverage_standard,
            MarginMode::MarketMaker => self.max_leverage_market_maker,
        }
    }
}

impl Default for OptionRiskPolicy {
    fn default() -> Self {
        Self {
            underlying_id: 1,
            max_leverage_standard: 5,
            max_leverage_market_maker: 8,
            im_floor_rate: Fixed::from_units(1) / Fixed::from_units(10),
            mm_floor_rate: Fixed::from_units(8) / Fixed::from_units(100),
            im_buffer: Fixed::from_units(11) / Fixed::from_units(10),
            mm_buffer: Fixed::from_units(8) / Fixed::from_units(10),
            max_short_notional_per_account: Fixed::ZERO,
            max_short_contracts_per_contract: Fixed::ZERO,
            max_open_interest_per_contract: Fixed::ZERO,
            close_only_health: Fixed::from_units(125) / Fixed::from_units(100),
            liquidation_health: Fixed::from_units(1),
            liquidation_penalty: Fixed::ZERO,
            max_risk_age_ms: 5_000,
        }
    }
}

/// One contract's off-ledger mark/IV and stress values. `mark` and `iv` are per
/// share; `stress_*` are per contract before the leverage cap and percentage
/// floors are applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionMark {
    pub contract: ContractId,
    pub mark: Fixed,
    pub iv: Fixed,
    pub stress_im_per_contract: Fixed,
    pub stress_mm_per_contract: Fixed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionRiskCheckpoint {
    pub underlying_id: UnderlyingId,
    pub underlying_price: Fixed,
    pub epoch: u64,
    pub ts_ms: u64,
    pub marks: Vec<OptionMark>,
}

impl OptionRiskCheckpoint {
    pub fn mark(&self, contract: ContractId) -> Option<OptionMark> {
        self.marks
            .iter()
            .find(|mark| mark.contract == contract)
            .copied()
    }
}

/// Maximum number of risk-checkpoint epochs a short placement may trail the
/// current replicated epoch. The pricer refreshes checkpoints periodically
/// (about every 2 s by default), so a human-paced quote/submit cycle remains
/// valid inside this bounded window; genuinely stale or future epochs still
/// reject with `stale_risk`. Paid-in-full buys and reduce-only orders do not
/// depend on the checkpoint and ignore it.
pub const RISK_EPOCH_ACCEPT_WINDOW: u64 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionMarginQuote {
    pub user: UserId,
    pub contract: ContractId,
    pub side: OrderSide,
    pub contracts: Fixed,
    pub premium: Fixed,
    pub notional: Fixed,
    pub initial_margin: Fixed,
    pub maintenance_margin: Fixed,
    pub fee: Fixed,
    pub required_hold: Fixed,
    pub effective_leverage: Fixed,
    pub max_contracts: Fixed,
    pub risk_epoch: u64,
    pub available: Fixed,
    pub seq: u64,
}

/// One replicated risk-close decision. It is idempotent by `decision_id` and
/// frozen after apply, so a worker restart or a duplicate proposal from another
/// replica cannot move collateral twice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionLiquidation {
    #[serde(
        serialize_with = "serialize_u128",
        deserialize_with = "deserialize_u128"
    )]
    pub decision_id: DecisionId,
    pub user: UserId,
    pub contract: ContractId,
    pub position_seq: u64,
    pub mark_epoch: u64,
    pub mark: Fixed,
    pub execution_price: Fixed,
    pub bankruptcy_price: Fixed,
    pub contracts: Fixed,
    pub margin_released: Fixed,
    pub cost: Fixed,
    pub fee: Fixed,
    pub insurance_draw: Fixed,
    pub shortfall: Fixed,
    pub reason: String,
    pub evidence: String,
    pub created_seq: u64,
    /// Penalty actually paid into the insurance pool. A user with no remaining
    /// collateral pays no penalty; the unpaid remainder joins the close
    /// cost/fee deficit and follows the pool/shortfall waterfall. Frozen with
    /// the decision.
    #[serde(default)]
    pub penalty: Fixed,
}

/// Account-level margin view for one underlying. V1 sums per-position
/// requirements; it does not net spreads or long option value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionAccountRisk {
    pub user: UserId,
    pub underlying_id: UnderlyingId,
    pub cash: Fixed,
    pub margin_equity: Fixed,
    pub initial_margin: Fixed,
    pub maintenance_margin: Fixed,
    pub free_margin: Fixed,
    pub health: Fixed,
    pub close_only: bool,
    /// Account health at or below this value starts a risk-close (1.00 by
    /// default). Zero means the plan does not allow forced liquidation.
    #[serde(default)]
    pub liquidation_health: Fixed,
    /// Replicated checkpoint timestamp and policy freshness window. The risk
    /// worker refuses to propose a close from an aged checkpoint.
    #[serde(default)]
    pub risk_ts_ms: u64,
    #[serde(default)]
    pub risk_max_age_ms: u64,
    pub risk_epoch: u64,
    pub seq: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum OptionPositionState {
    Open,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionPosition {
    pub user: UserId,
    pub contract: ContractId,
    /// Signed contract count: positive long, negative short.
    pub size: Fixed,
    /// Average premium per underlying unit (engine price).
    pub entry_price: Fixed,
    /// Collateral held for a short position; zero for a long.
    pub margin: Fixed,
    pub realized_pnl: Fixed,
    /// Per-contract snapshot of the last risk values used for this position.
    pub im_per_contract: Fixed,
    pub mm_per_contract: Fixed,
    pub risk_epoch: u64,
    pub margin_mode: MarginMode,
    pub requested_leverage: u32,
    pub state: OptionPositionState,
    pub opened_seq: u64,
    pub updated_seq: u64,
}

impl OptionPosition {
    pub const fn empty(user: UserId, contract: ContractId) -> Self {
        Self {
            user,
            contract,
            size: Fixed::ZERO,
            entry_price: Fixed::ZERO,
            margin: Fixed::ZERO,
            realized_pnl: Fixed::ZERO,
            im_per_contract: Fixed::ZERO,
            mm_per_contract: Fixed::ZERO,
            risk_epoch: 0,
            margin_mode: MarginMode::Standard,
            requested_leverage: 0,
            state: OptionPositionState::Closed,
            opened_seq: 0,
            updated_seq: 0,
        }
    }

    pub fn is_long(&self) -> bool {
        self.size.raw() > 0
    }

    pub fn is_short(&self) -> bool {
        self.size.raw() < 0
    }

    pub fn abs_size(&self) -> Fixed {
        self.size.abs()
    }

    pub fn is_open(&self) -> bool {
        self.size != Fixed::ZERO && self.state != OptionPositionState::Closed
    }

    pub fn notional(&self, underlying_price: Fixed, strike: Fixed, multiplier: Fixed) -> Fixed {
        underlying_price.max(strike).max(Fixed::ZERO) * multiplier * self.abs_size()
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
}

/// Per-target close-only gate. A lost engine write or a stale routing table
/// moves the target close-only until an operator reconciles it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetStatus {
    pub target: TargetId,
    pub close_only: bool,
    pub reason: String,
    pub updated_seq: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderIntent {
    #[serde(
        serialize_with = "serialize_u128",
        deserialize_with = "deserialize_u128"
    )]
    pub id: OrderId,
    #[serde(
        serialize_with = "serialize_u128",
        deserialize_with = "deserialize_u128"
    )]
    pub client_key: ClientKey,
    pub user: UserId,
    pub contract: ContractId,
    pub side: OrderSide,
    pub price: Fixed,
    pub volume: Fixed,
    pub filled_volume: Fixed,
    pub reduce_only: bool,
    pub margin_mode: MarginMode,
    pub requested_leverage: u32,
    pub risk_epoch: u64,
    /// Initial-margin snapshot per contract at placement. Zero for a buy.
    pub im_per_contract: Fixed,
    pub mm_per_contract: Fixed,
    pub max_initial_margin: Fixed,
    #[serde(
        serialize_with = "serialize_u128",
        deserialize_with = "deserialize_u128"
    )]
    pub hold_id: HoldId,
    pub hold_asset: AssetId,
    /// The initial amount placed in the hold bucket; fills consume it.
    pub hold_amount: Fixed,
    pub state: OrderState,
    pub cancel_pending: bool,
    pub pending_amend: Option<PendingAmend>,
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

    pub fn is_buy(&self) -> bool {
        self.side == OrderSide::Buy
    }

    pub fn premium_notional(&self, price: Fixed) -> Fixed {
        price * self.volume
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxRecord {
    #[serde(
        serialize_with = "serialize_u128",
        deserialize_with = "deserialize_u128"
    )]
    pub order_id: OrderId,
    pub kind: OutboxKind,
    pub state: OutboxState,
    pub attempts: u32,
    pub seq: u64,
}

/// A short advisory claim held by one options dispatcher. The lease is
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeDirection {
    /// Spot user -> spot escrow -> options collateral.
    Deposit,
    /// Options collateral -> spot escrow -> spot user.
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
    /// Withdraw only: the options collateral debit was applied.
    OptionsApplied,
    Complete,
    Failed,
}

impl BridgeState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::SpotSourceApplied => "spot_source_applied",
            Self::SpotDestinationApplied => "spot_destination_applied",
            Self::OptionsApplied => "options_applied",
            Self::Complete => "complete",
            Self::Failed => "failed",
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Complete | Self::Failed)
    }
}

/// The next legal state for a transfer. The order is direction-specific:
/// deposits move spot first and credit options last; withdrawals debit options
/// first and move spot last.
pub const fn bridge_next(direction: BridgeDirection, state: BridgeState) -> Option<BridgeState> {
    match (direction, state) {
        (BridgeDirection::Deposit, BridgeState::Pending) => Some(BridgeState::SpotSourceApplied),
        (BridgeDirection::Deposit, BridgeState::SpotSourceApplied) => {
            Some(BridgeState::SpotDestinationApplied)
        }
        (BridgeDirection::Deposit, BridgeState::SpotDestinationApplied) => {
            Some(BridgeState::Complete)
        }
        (BridgeDirection::Withdraw, BridgeState::Pending) => Some(BridgeState::OptionsApplied),
        (BridgeDirection::Withdraw, BridgeState::OptionsApplied) => {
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeBackingView {
    pub asset: AssetId,
    pub spot_escrow: Fixed,
    pub liability: Fixed,
    pub backed: bool,
    pub reason: String,
    pub updated_ms: u64,
    pub updated_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeTransferView {
    pub transfer_id: String,
    pub user: UserId,
    pub asset: AssetId,
    pub amount: Fixed,
    pub direction: String,
    pub state: String,
    pub reason: String,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub updated_seq: u64,
}

impl BridgeTransferView {
    pub fn into_transfer(self) -> Result<BridgeTransfer, OptionErrorCode> {
        Ok(BridgeTransfer {
            transfer_id: self
                .transfer_id
                .parse()
                .map_err(|_| OptionErrorCode::InvalidBridgeTransfer)?,
            user: self.user,
            asset: self.asset,
            amount: self.amount,
            direction: match self.direction.as_str() {
                "deposit" => BridgeDirection::Deposit,
                "withdraw" => BridgeDirection::Withdraw,
                _ => return Err(OptionErrorCode::InvalidBridgeTransfer),
            },
            state: match self.state.as_str() {
                "pending" => BridgeState::Pending,
                "spot_source_applied" => BridgeState::SpotSourceApplied,
                "spot_destination_applied" => BridgeState::SpotDestinationApplied,
                "options_applied" => BridgeState::OptionsApplied,
                "complete" => BridgeState::Complete,
                "failed" => BridgeState::Failed,
                _ => return Err(OptionErrorCode::InvalidBridgeTransfer),
            },
            reason: self.reason,
            created_ms: self.created_ms,
            updated_ms: self.updated_ms,
            updated_seq: self.updated_seq,
        })
    }
}

impl From<&BridgeTransfer> for BridgeTransferView {
    fn from(transfer: &BridgeTransfer) -> Self {
        Self {
            transfer_id: transfer.transfer_id.to_string(),
            user: transfer.user,
            asset: transfer.asset,
            amount: transfer.amount,
            direction: transfer.direction.as_str().to_string(),
            state: transfer.state.as_str().to_string(),
            reason: transfer.reason.clone(),
            created_ms: transfer.created_ms,
            updated_ms: transfer.updated_ms,
            updated_seq: transfer.updated_seq,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeStats {
    pub pending: u64,
    pub complete: u64,
    pub failed: u64,
    pub backed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InsuranceFund {
    pub pool: u32,
    pub balance: Fixed,
}

/// One immutable settlement price record for an expired contract. The record
/// is written once and every later settle/read replays from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpirySettlement {
    pub contract: ContractId,
    pub epoch: u64,
    pub settlement_price: Fixed,
    pub settlement_ts: u64,
    pub evidence: String,
    pub created_seq: u64,
}

/// Per-(contract,user) exercise/settlement record. It stays after the
/// position is closed so expiry history is reproducible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionSettlement {
    pub contract: ContractId,
    pub user: UserId,
    pub contracts: Fixed,
    pub settlement_price: Fixed,
    /// Intrinsic value per underlying unit.
    pub intrinsic: Fixed,
    /// Total settlement cash before fees.
    pub value: Fixed,
    pub fee: Fixed,
    /// Amount not covered by the user's own collateral.
    pub shortfall: Fixed,
    pub long: bool,
    pub seq: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionRiskView {
    pub contract: ContractId,
    pub mark: Option<OptionMark>,
    pub insurance: Option<InsuranceFund>,
    pub open_interest: Fixed,
    pub positions: u64,
    pub risk_epoch: u64,
    pub seq: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OptionEventKind {
    Fill,
    Rested,
    Cancelled,
    Triggered,
    Expired,
    Rejected,
    Amended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionEvent {
    pub event_id: EventId,
    pub kind: OptionEventKind,
    pub order_sequence: u64,
    pub counterparty_sequence: Option<u64>,
    pub previous_sequence: Option<u64>,
    pub side: OrderSide,
    pub price: Fixed,
    pub volume: Fixed,
    pub notional: Fixed,
    pub taker_fee: Fixed,
    pub maker_fee: Fixed,
}

/// Liquidity role of one side of a replicated fill record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OptionLiquidity {
    Maker,
    Taker,
}

impl OptionLiquidity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Maker => "MAKER",
            Self::Taker => "TAKER",
        }
    }
}

/// Public trade id parity with `/eapi/v1/trades`: derive from the engine event
/// `(log_index, ordinal)` so both endpoints agree.
pub fn option_trade_id(event_id: EventId) -> u64 {
    event_id
        .log_index
        .saturating_mul(1_000)
        .saturating_add(u64::from(event_id.ordinal))
}

/// One replicated user-side fill record keyed by the engine event
/// `(log_index, ordinal)` plus the user's order id. Both sides of an engine
/// fill are recorded with the same `trade_id`; each side carries its own
/// liquidity role, realized PnL and fee. The snapshot serializes these rows
/// (v5); reads filter by user/contract/order/time/trade id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionFillRecord {
    pub log_index: u64,
    pub ordinal: u32,
    pub trade_id: u64,
    #[serde(
        serialize_with = "serialize_u128",
        deserialize_with = "deserialize_u128"
    )]
    pub order_id: OrderId,
    /// Counterparty order id, or 0 when the counterparty is a synthetic
    /// clearing/stop side with no ledger order.
    #[serde(
        serialize_with = "serialize_u128",
        deserialize_with = "deserialize_u128"
    )]
    pub counterparty_order_id: OrderId,
    pub user: UserId,
    pub contract: ContractId,
    /// The user's own order side, not the engine taker side.
    pub side: OrderSide,
    pub price: Fixed,
    pub volume: Fixed,
    /// Gross quote notional (`price * volume * contract_multiplier`).
    pub notional: Fixed,
    /// Signed quote fee booked for this side (positive = charge).
    pub fee: Fixed,
    pub fee_asset: AssetId,
    pub liquidity: OptionLiquidity,
    /// Realized PnL contributed by this fill for this user's position.
    pub realized_pnl: Fixed,
    /// Replicated engine order timestamp of the taker/intake entry, ms.
    pub time_ms: u64,
    pub client_order_id: Option<String>,
}

/// One user-scoped change derived from an applied command. The private BFF
/// stream uses this instead of polling every contract; it is not part of the
/// replicated command or snapshot shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OptionUserEventKind {
    OrderChanged,
    Fill,
    RiskChanged,
    TransferChanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionUserEvent {
    pub user: UserId,
    pub contract: ContractId,
    pub order_id: Option<OrderId>,
    pub kind: OptionUserEventKind,
    /// Exact engine fill for `Fill`; the BFF projects `l/L/z/N/n` from it.
    pub fill: Option<OptionEvent>,
}

/// One applied ledger entry's affected-user batch. `seq` is the applied
/// sequence after the entry; a batch with no events still advances it so a
/// reconnecting consumer does not see a false gap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedUserEvents {
    pub seq: u64,
    pub events: Vec<OptionUserEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OptionCommand {
    Noop,
    ConfigureContract {
        spec: OptionContractSpec,
    },
    SetRiskPolicy {
        policy: OptionRiskPolicy,
    },
    /// Replicated stress surface. `apply` validates monotonic epochs and
    /// non-negative, ordered stress values; pricing itself stays off-ledger.
    SetRiskCheckpoint {
        checkpoint: OptionRiskCheckpoint,
    },
    /// Options-ledger half of the collateral bridge. Idempotent by transfer id.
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
    /// Reserve premium (buy) or initial margin (sell/write) and create the
    /// order/submit-outbox record. `now_ms` is a replicated tick used only for
    /// the deterministic
    /// risk-checkpoint freshness check.
    PlaceOptionIntent {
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
        /// Complete engine order the dispatcher submits after this intent is
        /// durable. The BFF builds it from the same ticket/engine symbol.
        engine_order: Order,
    },
    CancelOptionIntent {
        order_id: OrderId,
    },
    /// Replace price/open volume and adjust the premium/margin hold. The
    /// engine write is performed by the dispatcher; the ingestor confirms the
    /// pending terms when the replicated `Amended` event arrives.
    AmendOptionIntent {
        order_id: OrderId,
        new_price: Fixed,
        new_volume: Fixed,
        now_ms: u64,
    },
    /// Move a target close-only (a lost engine write) or clear the gate after
    /// reconciliation.
    SetTargetStatus {
        target: TargetId,
        close_only: bool,
        reason: String,
    },
    BindOptionOrder {
        order_id: OrderId,
        engine_id: u64,
        engine_sequence: u64,
    },
    RejectOptionOrder {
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
    CancelOptionOrder {
        order_id: OrderId,
    },
    ExpireOptionOrder {
        order_id: OrderId,
    },
    /// Apply ordered engine events for one target.
    ApplyOptionEvents {
        target: TargetId,
        engine_id: u64,
        events: Arc<Vec<OptionEvent>>,
    },
    /// Adjust a short position's collateral after a risk-policy top-up or
    /// release. Idempotent by `decision_id` and position sequence.
    AdjustOptionMargin {
        decision_id: DecisionId,
        user: UserId,
        contract: ContractId,
        position_seq: u64,
        target_initial_margin: Fixed,
        risk_epoch: u64,
    },
    /// Force-close a short position at the supplied execution price. The
    /// ledger validates the epoch/sequence/health, releases the position's
    /// margin, charges the close fee, and draws the insurance pool for any
    /// uncovered cost. Idempotent by `decision_id`; a decision is frozen once
    /// applied. `now_ms` is the replicated freshness tick.
    LiquidateOptionPosition {
        decision_id: DecisionId,
        user: UserId,
        contract: ContractId,
        position_seq: u64,
        mark_epoch: u64,
        execution_price: Fixed,
        reason: String,
        evidence: String,
        now_ms: u64,
    },
    /// Settle one bounded page of an expired contract. A zero
    /// `max_positions` means the whole book in one apply. Repeating the same
    /// epoch/price is idempotent; a different price is rejected.
    SettleExpiryBatch {
        contract: ContractId,
        epoch: u64,
        settlement_price: Fixed,
        settlement_ts: u64,
        evidence: String,
        max_positions: u32,
    },
    /// Mark a contract close-only, halted or settled after the expiry worker
    /// has completed its phase. This never changes the settlement price.
    SetContractStatus {
        contract: ContractId,
        status: ContractStatus,
    },
    /// Fund a grouped insurance pool from the options ledger's external
    /// boundary. Idempotent by `transfer_id` in the reserved namespace.
    FundInsurance {
        transfer_id: TransferId,
        pool: u32,
        asset: AssetId,
        amount: Fixed,
    },
    /// Claim up to `limit` pending outbox records for one dispatcher.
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
    /// Advance a bridge transfer to its next legal state.
    AdvanceBridgeTransfer {
        transfer_id: TransferId,
        to: BridgeState,
        now_ms: u64,
    },
    /// Mark a transfer failed (fatal spot/options rejection).
    FailBridgeTransfer {
        transfer_id: TransferId,
        reason: String,
        now_ms: u64,
    },
    /// Record the bridge reconciliation observation and gate new risk when the
    /// spot escrow does not cover options user collateral.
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
        commands: Vec<OptionCommand>,
    },
    /// `PlaceOptionIntent` with the original client order id persisted in the
    /// ledger mapping. Appended last so existing postcard variant indices
    /// stay stable.
    PlaceOptionIntentWithClientOrderId {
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
        client_order_id: String,
        engine_order: Order,
    },
    /// The engine rejected a cancel request (not `OrderNotFound`, which is
    /// settled as terminal). Clears the ledger `cancel_pending` flag and
    /// retires the cancel outbox record so the order stays open without a
    /// stuck pending cancel. Appended last so existing postcard variant
    /// indices stay stable.
    RejectCancelIntent {
        order_id: OrderId,
    },
    /// The dispatcher accepted an engine amend and observed its `Amended`
    /// response event. Records the new engine sequence before the ordered
    /// event page is ingested so a cancel queued behind a pending amend can
    /// address the amended order even if the confirmation event is lost.
    /// Appended last so existing postcard variant indices stay stable.
    AckAmendDispatchAt {
        order_id: OrderId,
        engine_sequence: u64,
    },
    /// Administratively close one option contract for chain rotation:
    /// force-expire every working order, release its hold, settle every open
    /// position at the supplied price (or the fresh replicated underlying
    /// price when zero), release short margin, and tombstone the contract as
    /// `Delisted`. Idempotent once terminal. Appended last so existing
    /// postcard variant indices stay stable.
    AdminCloseContract {
        contract: ContractId,
        settlement_price: Fixed,
        now_ms: u64,
        reason: String,
    },
    /// Correct a non-terminal contract's session schedule in place. Existing
    /// orders, positions, collateral and settlement history are preserved.
    /// Appended last so existing postcard variant indices stay stable.
    RescheduleContract {
        contract: ContractId,
        expiry_ts: u64,
        last_trade_ts: u64,
        settlement_ts: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OptionErrorCode {
    InvalidContract,
    ContractExists,
    UnknownContract,
    UnknownOrder,
    UnknownTarget,
    UnknownSequence,
    InsufficientCollateral,
    InvalidOrder,
    DuplicateClientKey,
    TransferConflict,
    AmendPending,
    NoPendingAmend,
    StaleRisk,
    RiskCheckpointMissing,
    InvalidRiskPolicy,
    InvalidRiskCheckpoint,
    ContractNotTrading,
    ContractClosed,
    ContractNotExpired,
    ExpiryAlreadySettled,
    InvalidSettlementPrice,
    TargetClosed,
    DecisionConflict,
    PositionLimit,
    InvalidBatch,
    UnknownBridgeTransfer,
    InvalidBridgeTransfer,
    InvalidBridgeTransition,
    BridgeNotBacked,
    UnknownInsurancePool,
    MarginTopUpRequired,
    UnknownPosition,
    QuoteExceeded,
    LeverageAboveCap,
    AccountCloseOnly,
    OpenOrdersRemain,
    AccountHealthy,
}

impl OptionErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidContract => "invalid_contract",
            Self::ContractExists => "contract_exists",
            Self::UnknownContract => "unknown_contract",
            Self::UnknownOrder => "unknown_order",
            Self::UnknownTarget => "unknown_target",
            Self::UnknownSequence => "unknown_sequence",
            Self::InsufficientCollateral => "insufficient_collateral",
            Self::InvalidOrder => "invalid_order",
            Self::DuplicateClientKey => "duplicate_client_key",
            Self::TransferConflict => "transfer_conflict",
            Self::AmendPending => "amend_pending",
            Self::NoPendingAmend => "no_pending_amend",
            Self::StaleRisk => "stale_risk",
            Self::RiskCheckpointMissing => "risk_checkpoint_missing",
            Self::InvalidRiskPolicy => "invalid_risk_policy",
            Self::InvalidRiskCheckpoint => "invalid_risk_checkpoint",
            Self::ContractNotTrading => "contract_not_trading",
            Self::ContractClosed => "contract_closed",
            Self::ContractNotExpired => "contract_not_expired",
            Self::ExpiryAlreadySettled => "expiry_already_settled",
            Self::InvalidSettlementPrice => "invalid_settlement_price",
            Self::TargetClosed => "target_closed",
            Self::DecisionConflict => "decision_conflict",
            Self::PositionLimit => "position_limit",
            Self::InvalidBatch => "invalid_batch",
            Self::UnknownBridgeTransfer => "unknown_bridge_transfer",
            Self::InvalidBridgeTransfer => "invalid_bridge_transfer",
            Self::InvalidBridgeTransition => "invalid_bridge_transition",
            Self::BridgeNotBacked => "bridge_not_backed",
            Self::UnknownInsurancePool => "unknown_insurance_pool",
            Self::MarginTopUpRequired => "margin_top_up_required",
            Self::UnknownPosition => "unknown_position",
            Self::QuoteExceeded => "quote_exceeded",
            Self::LeverageAboveCap => "leverage_above_cap",
            Self::AccountCloseOnly => "account_close_only",
            Self::OpenOrdersRemain => "open_orders_remain",
            Self::AccountHealthy => "account_healthy",
        }
    }
}

impl std::str::FromStr for OptionErrorCode {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Ok(match value {
            "invalid_contract" => Self::InvalidContract,
            "contract_exists" => Self::ContractExists,
            "unknown_contract" => Self::UnknownContract,
            "unknown_order" => Self::UnknownOrder,
            "unknown_target" => Self::UnknownTarget,
            "unknown_sequence" => Self::UnknownSequence,
            "insufficient_collateral" => Self::InsufficientCollateral,
            "invalid_order" => Self::InvalidOrder,
            "duplicate_client_key" => Self::DuplicateClientKey,
            "transfer_conflict" => Self::TransferConflict,
            "amend_pending" => Self::AmendPending,
            "no_pending_amend" => Self::NoPendingAmend,
            "stale_risk" => Self::StaleRisk,
            "risk_checkpoint_missing" => Self::RiskCheckpointMissing,
            "invalid_risk_policy" => Self::InvalidRiskPolicy,
            "invalid_risk_checkpoint" => Self::InvalidRiskCheckpoint,
            "contract_not_trading" => Self::ContractNotTrading,
            "contract_closed" => Self::ContractClosed,
            "contract_not_expired" => Self::ContractNotExpired,
            "expiry_already_settled" => Self::ExpiryAlreadySettled,
            "invalid_settlement_price" => Self::InvalidSettlementPrice,
            "target_closed" => Self::TargetClosed,
            "decision_conflict" => Self::DecisionConflict,
            "position_limit" => Self::PositionLimit,
            "invalid_batch" => Self::InvalidBatch,
            "unknown_bridge_transfer" => Self::UnknownBridgeTransfer,
            "invalid_bridge_transfer" => Self::InvalidBridgeTransfer,
            "invalid_bridge_transition" => Self::InvalidBridgeTransition,
            "bridge_not_backed" => Self::BridgeNotBacked,
            "unknown_insurance_pool" => Self::UnknownInsurancePool,
            "margin_top_up_required" => Self::MarginTopUpRequired,
            "unknown_position" => Self::UnknownPosition,
            "quote_exceeded" => Self::QuoteExceeded,
            "leverage_above_cap" => Self::LeverageAboveCap,
            "account_close_only" => Self::AccountCloseOnly,
            "open_orders_remain" => Self::OpenOrdersRemain,
            "account_healthy" => Self::AccountHealthy,
            _ => return Err(()),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OptionOutcome {
    Empty,
    Configured {
        contract: ContractId,
    },
    Applied {
        available: Fixed,
        held: Fixed,
    },
    RiskPolicy {
        underlying: UnderlyingId,
        epoch: u64,
    },
    RiskCheckpoint {
        underlying: UnderlyingId,
        epoch: u64,
        contracts: u32,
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
    OutboxClaimed {
        records: Vec<OutboxRecord>,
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
    MarginAdjusted {
        decision_id: DecisionId,
        user: UserId,
        contract: ContractId,
        margin: Fixed,
    },
    Liquidated {
        decision_id: DecisionId,
        user: UserId,
        contract: ContractId,
        contracts: Fixed,
        execution_price: Fixed,
        bankruptcy_price: Fixed,
        margin_released: Fixed,
        insurance_draw: Fixed,
        shortfall: Fixed,
        #[serde(default)]
        penalty: Fixed,
    },
    ExpirySettled {
        contract: ContractId,
        epoch: u64,
        settlement_price: Fixed,
        exercises: u32,
        done: bool,
    },
    ContractStatus {
        contract: ContractId,
        status: ContractStatus,
    },
    InsuranceFunded {
        pool: u32,
        balance: Fixed,
    },
    Rejected {
        code: OptionErrorCode,
    },
    Batch {
        applied: u32,
    },
    AdminClosed {
        contract: ContractId,
        orders_expired: u32,
        positions_settled: u32,
        settlement_price: Fixed,
        settlement_ts: u64,
        status: ContractStatus,
        already_closed: bool,
    },
    /// The replicated contract session schedule was corrected in place.
    ContractRescheduled {
        contract: ContractId,
        expiry_ts: u64,
        last_trade_ts: u64,
        settlement_ts: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionResponse {
    pub seq: u64,
    pub outcome: OptionOutcome,
    pub records: Vec<OutboxRecord>,
    pub batch: Vec<OptionResponse>,
}

impl OptionResponse {
    pub const fn none() -> Self {
        Self {
            seq: 0,
            outcome: OptionOutcome::Empty,
            records: Vec::new(),
            batch: Vec::new(),
        }
    }

    pub const fn is_ok(&self) -> bool {
        !matches!(self.outcome, OptionOutcome::Rejected { .. })
    }
}

/// Public account view: options collateral only. Spot balances live in the
/// spot ledger.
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionPositionView {
    pub position: OptionPosition,
    pub mark: Option<OptionMark>,
    pub contract: OptionContractSpec,
}

/// Page-level position read: contract specs and marks are keyed once per
/// contract on the page while the rows stay a flat list of copyable positions.
/// `positions_page` and `positions_by_contract` return this shape so a 512-row
/// page does not clone a full contract spec per row.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionPositionPage {
    pub contracts: BTreeMap<ContractId, OptionContractSpec>,
    pub marks: BTreeMap<ContractId, OptionMark>,
    pub positions: Vec<OptionPosition>,
}

impl OptionPositionPage {
    pub fn len(&self) -> usize {
        self.positions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.positions.is_empty()
    }

    pub fn contract(&self, contract: ContractId) -> Option<&OptionContractSpec> {
        self.contracts.get(&contract)
    }

    pub fn mark(&self, contract: ContractId) -> Option<OptionMark> {
        self.marks.get(&contract).copied()
    }
}

/// One coherent per-user read: collateral, positions, transfers and the
/// contract risk snapshot. The BFF uses this as its poll unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserStateView {
    pub user: UserId,
    pub asset: AssetId,
    pub contract: ContractId,
    pub account: AccountView,
    pub positions: Vec<OptionPositionView>,
    pub transfers: Vec<BridgeTransferView>,
    pub mark: Option<OptionMark>,
    pub risk: Option<OptionRiskView>,
    pub margin: Option<OptionAccountRisk>,
    pub settlement: Option<OptionSettlement>,
    pub seq: u64,
}

/// One atomic per-user read across every contract. The private WebSocket hub
/// uses it for the connect/resync snapshot and for coalesced account updates;
/// it is the N-contract replacement for N `GetUserState` calls.
/// Underlying-wide account, positions and aggregate margin snapshot for one
/// user (#63d). Used by `/options/v1/account?underlying=` during expiry
/// rotation so the caller does not need to select a contract target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionUnderlyingAccountView {
    pub user: UserId,
    pub underlying_id: UnderlyingId,
    pub asset: AssetId,
    pub account: AccountView,
    pub positions: Vec<OptionPositionView>,
    pub margin: Option<OptionAccountRisk>,
    pub seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserOverviewView {
    pub user: UserId,
    pub asset: AssetId,
    pub account: AccountView,
    pub positions: Vec<OptionPositionView>,
    pub orders: Vec<OrderView>,
    pub transfers: Vec<BridgeTransferView>,
    pub settlements: Vec<OptionSettlement>,
    /// Aggregate account risk when the user has a position; `None` otherwise.
    pub risk: Option<OptionAccountRisk>,
    pub seq: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionStats {
    pub accounts: u64,
    pub holds: u64,
    pub contracts: u64,
    /// Contracts currently accepting new risk.
    #[serde(default)]
    pub contracts_trading: u64,
    /// Contracts accepting reductions/cancels only.
    #[serde(default)]
    pub contracts_close_only: u64,
    /// Contracts past their last trade time but not settled.
    #[serde(default)]
    pub contracts_expired: u64,
    /// Contracts with a final settlement record.
    #[serde(default)]
    pub contracts_settled: u64,
    pub positions: u64,
    pub orders: u64,
    pub pending_outbox: u64,
    pub outbox_leases: u64,
    pub insurance_pools: u64,
    pub settlements: u64,
    /// Retained per-user settlement records (capped).
    #[serde(default)]
    pub settlement_records: u64,
    pub margin_decisions: u64,
    pub liquidations: u64,
    /// Retained collateral idempotency records (capped).
    #[serde(default)]
    pub transfers: u64,
    pub bridge_pending: u64,
    pub bridge_complete: u64,
    pub bridge_failed: u64,
    /// Reduce-only fills whose quantity exceeded the remaining position. The
    /// excess is dropped instead of opening the opposite side (#56/R4).
    #[serde(default)]
    pub reduce_only_excess_fills: u64,
    /// Risk-checkpoint marks ignored because the contract is unknown or
    /// terminal (#56/R2).
    #[serde(default)]
    pub ignored_marks: u64,
    pub seq: u64,
}

// Shared plumbing (network/api/store) uses the historical `Ledger*` names.
// The authoritative payloads are the option types above.
pub type LedgerCommand = OptionCommand;
pub type LedgerResponse = OptionResponse;
pub type LedgerOutcome = OptionOutcome;

impl std::fmt::Display for OptionCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Noop => f.write_str("noop"),
            Self::ConfigureContract { spec } => {
                write!(f, "configure_contract({})", spec.contract_id)
            }
            Self::SetRiskPolicy { policy } => {
                write!(f, "set_risk_policy({})", policy.underlying_id)
            }
            Self::SetRiskCheckpoint { checkpoint } => write!(
                f,
                "set_risk_checkpoint({},{},{})",
                checkpoint.underlying_id,
                checkpoint.epoch,
                checkpoint.marks.len()
            ),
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
            Self::PlaceOptionIntent {
                order_id,
                user,
                contract,
                ..
            } => write!(f, "place_option({order_id},{user},{contract})"),
            Self::CancelOptionIntent { order_id } => write!(f, "cancel_option({order_id})"),
            Self::PlaceOptionIntentWithClientOrderId {
                order_id,
                client_order_id,
                ..
            } => write!(
                f,
                "place_option({order_id},client_order_id={client_order_id})"
            ),
            Self::AmendOptionIntent {
                order_id,
                new_price,
                new_volume,
                ..
            } => write!(f, "amend_option({order_id},{new_price},{new_volume})"),
            Self::SetTargetStatus {
                target, close_only, ..
            } => write!(f, "set_target_status({target},{close_only})"),
            Self::BindOptionOrder {
                order_id,
                engine_sequence,
                ..
            } => write!(f, "bind_option({order_id},{engine_sequence})"),
            Self::RejectOptionOrder { order_id } => write!(f, "reject_option({order_id})"),
            Self::ConfirmAmend { order_id } => write!(f, "confirm_amend({order_id})"),
            Self::RejectAmend { order_id } => write!(f, "reject_amend({order_id})"),
            Self::AckAmendDispatch { order_id } => write!(f, "ack_amend_dispatch({order_id})"),
            Self::AckAmendDispatchAt {
                order_id,
                engine_sequence,
            } => write!(f, "ack_amend_dispatch_at({order_id},{engine_sequence})"),
            Self::RejectCancelIntent { order_id } => write!(f, "reject_cancel_intent({order_id})"),
            Self::CancelOptionOrder { order_id } => write!(f, "cancel_option_order({order_id})"),
            Self::ExpireOptionOrder { order_id } => write!(f, "expire_option({order_id})"),
            Self::ApplyOptionEvents { target, events, .. } => {
                write!(f, "apply_option_events({target},{})", events.len())
            }
            Self::AdjustOptionMargin {
                decision_id,
                user,
                contract,
                ..
            } => write!(f, "adjust_option_margin({decision_id},{user},{contract})"),
            Self::LiquidateOptionPosition {
                decision_id,
                user,
                contract,
                ..
            } => write!(
                f,
                "liquidate_option_position({decision_id},{user},{contract})"
            ),
            Self::SettleExpiryBatch {
                contract,
                epoch,
                settlement_price,
                ..
            } => write!(f, "settle_expiry({contract},{epoch},{settlement_price})"),
            Self::SetContractStatus { contract, status } => {
                write!(f, "set_contract_status({contract},{})", status.as_str())
            }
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
            } => write!(
                f,
                "claim_outbox(worker={worker},limit={limit},targets={})",
                targets.len()
            ),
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
            Self::AdminCloseContract {
                contract,
                settlement_price,
                ..
            } => write!(f, "admin_close_contract({contract},{settlement_price})"),
            Self::RescheduleContract {
                contract,
                expiry_ts,
                last_trade_ts,
                settlement_ts,
            } => write!(
                f,
                "reschedule_contract({contract},{last_trade_ts},{expiry_ts},{settlement_ts})"
            ),
            Self::Batch { commands } => write!(f, "batch({})", commands.len()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contract() -> OptionContractSpec {
        OptionContractSpec {
            contract_id: 1,
            target: 1,
            symbol_id: 1,
            underlying_id: 1,
            contract_multiplier: Fixed::from_units(100),
            quote_asset: 2,
            settlement_asset: 2,
            premium_asset: 2,
            expiry_ts: 1_800_000_000_000,
            last_trade_ts: 1_799_999_000_000,
            settlement_ts: 1_800_000_100_000,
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
            margin_tiers: vec![],
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            exercise_fee_rate: Fixed::ZERO,
            settlement_fee_rate: Fixed::ZERO,
            insurance_pool: 1,
        }
    }

    #[test]
    fn qqq_contract_intrinsic_and_notional() {
        let contract = contract();
        assert_eq!(
            contract.intrinsic(Fixed::from_units(520)),
            Fixed::from_units(20)
        );
        assert_eq!(contract.intrinsic(Fixed::from_units(480)), Fixed::ZERO);
        assert_eq!(
            contract.margin_notional(Fixed::from_units(500), Fixed::from_units(1)),
            Fixed::from_units(50_000)
        );
    }

    #[test]
    fn arc_event_page_keeps_the_vec_postcard_shape() {
        let event = OptionEvent {
            event_id: EventId {
                log_index: 7,
                ordinal: 0,
            },
            kind: OptionEventKind::Rested,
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
        let decoded: Arc<Vec<OptionEvent>> = postcard::from_bytes(&legacy).unwrap();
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

    #[test]
    fn order_ids_are_strings_in_json_and_integers_on_the_wire() {
        let id = u128::MAX;
        let intent = OrderIntent {
            id,
            client_key: id - 1,
            user: 7,
            contract: 1,
            side: OrderSide::Buy,
            price: Fixed::from_units(10),
            volume: Fixed::from_units(1),
            filled_volume: Fixed::ZERO,
            reduce_only: false,
            margin_mode: MarginMode::Standard,
            requested_leverage: 5,
            risk_epoch: 1,
            im_per_contract: Fixed::ZERO,
            mm_per_contract: Fixed::ZERO,
            max_initial_margin: Fixed::ZERO,
            hold_id: id - 2,
            hold_asset: 2,
            hold_amount: Fixed::from_units(1_000),
            state: OrderState::Open,
            cancel_pending: false,
            pending_amend: None,
            engine_id: Some(1),
            engine_sequence: Some(1),
            engine_order: Order::new(
                matchengine_raft::order_book::OrderSide::Buy,
                Fixed::from_units(10),
                Fixed::from_units(1),
                0,
            ),
            created_seq: 1,
            updated_seq: 2,
        };
        let json = serde_json::to_string(&intent).unwrap();
        assert!(json.contains(&format!("\"id\":\"{id}\"")));
        assert!(json.contains(&format!("\"client_key\":\"{}\"", id - 1)));
        let decoded: OrderIntent = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, intent);

        let bytes = postcard::to_allocvec(&intent).unwrap();
        let decoded: OrderIntent = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(decoded, intent);
    }
}
