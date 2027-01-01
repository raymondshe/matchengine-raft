//! Postcard grid payload types and pure conversions to `grid-core`.
//!
//! All prices/quantities are 18-scale `i128` raw integers, matching the engine's
//! `Fixed` representation without introducing a second decimal format.

use matchengine_grid_core::Fixed as CoreFixed;
use matchengine_raft::order_book::Fixed;
use serde::{Deserialize, Serialize};

use crate::state::Bucket;
use crate::types::{AssetId, OrderId, OrderSide, UserId};

/// High namespace bit for deterministic grid child order ids.
pub const GRID_ORDER_NAMESPACE: u128 = 1u128 << 120;
/// High namespace bit for deterministic grid close order ids.
pub const GRID_CLOSE_NAMESPACE: u128 = 1u128 << 121;
pub const GRID_HOLD_NAMESPACE: u128 = 1u128 << 119;

/// Deterministic child order id for `(strategy, level, slice)`.
pub fn grid_order_id(strategy_id: u64, level: u32, slice: u32) -> OrderId {
    GRID_ORDER_NAMESPACE | ((strategy_id as u128) << 80) | ((level as u128) << 40) | (slice as u128)
}

/// Deterministic hold id paired with [`grid_order_id`].
pub fn grid_hold_id(strategy_id: u64, level: u32, slice: u32) -> u128 {
    grid_order_id(strategy_id, level, slice) ^ GRID_HOLD_NAMESPACE
}

/// Deterministic order id for a grid close attempt.
///
/// Close orders live in their own namespace so they never decode as ladder
/// children; the attempt number keeps retries distinct while a terminal order
/// is still retained.
pub fn grid_close_order_id(strategy_id: u64, attempt: u64) -> OrderId {
    let strategy = (strategy_id as u128) & ((1u128 << 57) - 1);
    GRID_CLOSE_NAMESPACE | (strategy << 64) | u128::from(attempt)
}

/// Deterministic hold id paired with [`grid_close_order_id`].
pub fn grid_close_hold_id(order_id: OrderId) -> u128 {
    order_id ^ GRID_HOLD_NAMESPACE
}

/// True when `order_id` belongs to the grid close namespace.
pub fn is_grid_close_order(order_id: OrderId) -> bool {
    order_id & GRID_CLOSE_NAMESPACE == GRID_CLOSE_NAMESPACE && order_id >> 122 == 0
}

/// Decodes a deterministic grid child order id into `(strategy, level, slice)`.
/// Requires the grid namespace bit and zeroed bits above it so ordinary hashed
/// manual order ids are not misclassified.
pub fn decode_grid_order_id(order_id: OrderId) -> Option<(u64, u32, u32)> {
    if order_id & GRID_ORDER_NAMESPACE == 0 || order_id >> 121 != 0 {
        return None;
    }
    let strategy_id = ((order_id >> 80) & ((1u128 << 40) - 1)) as u64;
    let level = ((order_id >> 40) & ((1u128 << 40) - 1)) as u32;
    let slice = (order_id & ((1u128 << 40) - 1)) as u32;
    Some((strategy_id, level, slice))
}

/// Confirms an order/hold pair is a deterministic grid child, returning its
/// `(strategy, level, slice)`.
pub fn grid_child_identity(order_id: OrderId, hold_id: u128) -> Option<(u64, u32, u32)> {
    let identity = decode_grid_order_id(order_id)?;
    (grid_hold_id(identity.0, identity.1, identity.2) == hold_id).then_some(identity)
}

/// One generated grid level with its activation side (`0 = buy`, `1 = sell`,
/// `None` when the grid is armed and has no reference yet).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridLevelLayout {
    pub index: u32,
    pub price: i128,
    pub side: Option<u8>,
}

/// Rebuilds the exact interior ladder for display/detail reads.
pub fn grid_level_layout(
    params: &GridParams,
    reference: Option<i128>,
) -> Option<Vec<GridLevelLayout>> {
    let core_params = core_params(params, &GridRisk::default(), reference, None)?;
    let rules = core_rules(params);
    let prices = matchengine_grid_core::levels::build_levels(&core_params, &rules).ok()?;
    let mut levels = Vec::with_capacity(prices.len());
    for (index, price) in prices.into_iter().enumerate() {
        let side = reference.and_then(|reference| {
            matchengine_grid_core::levels::initial_side(price, fx(reference)).map(|side| match side
            {
                matchengine_grid_core::types::Side::Buy => 0,
                matchengine_grid_core::types::Side::Sell => 1,
            })
        });
        levels.push(GridLevelLayout {
            index: index as u32,
            price: price.raw(),
            side,
        });
    }
    Some(levels)
}

/// Traffic class recorded on the outbox so dispatchers reserve capacity for
/// risk and manual orders ahead of routine grid ladder traffic.
pub const TRAFFIC_RISK: u8 = 0;
pub const TRAFFIC_MANUAL: u8 = 1;
pub const TRAFFIC_GRID_LADDER: u8 = 2;

/// Fence target encoding shared with `grid-core`.
pub const FENCE_NONE: u8 = 0;
pub const FENCE_PAUSE: u8 = 1;
pub const FENCE_STOP: u8 = 2;
pub const FENCE_CLOSE: u8 = 3;

/// Status byte encoding matching [`status_code`].
pub const STATUS_ARMED: u8 = 0;
pub const STATUS_ACTIVE: u8 = 1;
pub const STATUS_PAUSED: u8 = 2;
pub const STATUS_STOPPING: u8 = 3;
pub const STATUS_STOPPED: u8 = 4;
pub const STATUS_COMPLETED: u8 = 5;
pub const STATUS_LIQUIDATED: u8 = 6;
pub const STATUS_EXPIRED: u8 = 7;
pub const STATUS_FAILED: u8 = 8;

/// Start-trigger encoding.
pub const TRIGGER_ABOVE: u8 = 0;
pub const TRIGGER_BELOW: u8 = 1;

/// Range-action encoding shared with `grid-core`.
pub const RANGE_ACTION_PAUSE: u8 = 0;
pub const RANGE_ACTION_CLOSE: u8 = 1;

/// Observation kind encoding.
pub const OBS_START_TRIGGER: u8 = 0;
pub const OBS_TAKE_PROFIT: u8 = 1;
pub const OBS_STOP_LOSS: u8 = 2;
pub const OBS_RANGE_EXIT: u8 = 3;

/// Transfer direction encoding.
pub const TRANSFER_ADD: u8 = 0;
pub const TRANSFER_TAKE: u8 = 1;

/// Pending-action kind encoding (matches `grid-core::PendingKind`).
pub const PENDING_REPLENISHMENT: u8 = 0;
pub const PENDING_ACTIVATION: u8 = 1;
pub const PENDING_CLOSE: u8 = 2;
pub const PENDING_CHILD_MISSING: u8 = 3;

/// Durable evidence of a replenishment/activation/close step that could not be
/// completed. The strategy is fenced in the same entry; the action is never
/// silently dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridPendingAction {
    pub key: u64,
    pub kind: u8,
    pub reason: u8,
    pub revision: u64,
    pub level: Option<u32>,
    pub side: Option<u8>,
    pub qty: i128,
    pub price: i128,
    pub fill_seq: u64,
}

/// Immutable strategy parameters plus the normalized product rules snapshot
/// used by `grid-core` at activation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridParams {
    pub product: u8,
    pub mode: u8,
    pub lower_price: i128,
    pub upper_price: i128,
    pub grid_count: u32,
    pub spacing: u8,
    pub quantity_per_grid: i128,
    pub leverage: u32,
    pub initial_position: i128,
    pub base_asset: AssetId,
    pub quote_asset: AssetId,
    pub margin_asset: AssetId,
    pub price_tick: i128,
    pub qty_step: i128,
    pub transfer_step: i128,
    pub min_qty: i128,
    pub max_grid_count: u32,
    pub allow_short: bool,
    pub allow_cross_zero: bool,
    pub max_leverage: u32,
    pub fee_buffer_bps: u64,
    pub initial_margin_rate_bps: u64,
    pub min_health_buffer: i128,
}

/// Optional start trigger for an `armed` strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridTrigger {
    pub price: i128,
    pub direction: u8,
}

/// Mutable risk fields stored on the strategy record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridRisk {
    pub take_profit: Option<i128>,
    pub stop_loss: Option<i128>,
    pub range_action: Option<u8>,
    pub exit_slippage_bps: u32,
}

/// Replicated operator policy for one product ledger cell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridPolicy {
    pub enabled: bool,
    pub max_grids_per_user: u32,
    pub max_children_per_grid: u32,
    pub max_active_grids: u32,
    /// Replicated admission controls (#69c). New fields are appended so the
    /// snapshot v12 -> v13 migration can supply defaults for legacy cells.
    pub max_grids_per_symbol: u32,
    pub max_same_fingerprint: u32,
    pub max_trigger_bucket: u32,
    pub max_tp_sl_bucket: u32,
    pub price_bucket_ticks: u32,
    pub max_grid_children_per_user: u32,
    pub max_grid_children_per_symbol: u32,
    pub reserved_risk_slots: u32,
    pub entries_enabled: bool,
}

impl Default for GridPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            max_grids_per_user: 10,
            max_children_per_grid: 200,
            max_active_grids: 10_000,
            max_grids_per_symbol: 200,
            max_same_fingerprint: 32,
            max_trigger_bucket: 64,
            max_tp_sl_bucket: 64,
            price_bucket_ticks: 100,
            max_grid_children_per_user: 2_000,
            max_grid_children_per_symbol: 1_000,
            reserved_risk_slots: 8,
            entries_enabled: true,
        }
    }
}

/// Snapshot v12 grid policy shape used only by the v12 decoder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GridPolicyV12 {
    pub enabled: bool,
    pub max_grids_per_user: u32,
    pub max_children_per_grid: u32,
    pub max_active_grids: u32,
}

impl From<GridPolicyV12> for GridPolicy {
    fn from(value: GridPolicyV12) -> Self {
        Self {
            enabled: value.enabled,
            max_grids_per_user: value.max_grids_per_user,
            max_children_per_grid: value.max_children_per_grid,
            max_active_grids: value.max_active_grids,
            ..Self::default()
        }
    }
}

impl From<GridPolicy> for GridPolicyV12 {
    fn from(value: GridPolicy) -> Self {
        Self {
            enabled: value.enabled,
            max_grids_per_user: value.max_grids_per_user,
            max_children_per_grid: value.max_children_per_grid,
            max_active_grids: value.max_active_grids,
        }
    }
}

/// Persisted strategy summary. Authoritative balances/holds/orders live in the
/// existing ledger maps keyed by [`crate::state::AccountOwner::Strategy`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridStrategyRecord {
    pub strategy_id: u64,
    pub owner_user_id: UserId,
    pub target: crate::types::TargetId,
    pub client_strategy_id: String,
    pub semantics_version: u32,
    pub status: u8,
    pub fence_target: u8,
    pub halt_reason: Option<u8>,
    pub stop_reason: Option<u8>,
    pub revision: u64,
    pub params: GridParams,
    pub risk: GridRisk,
    pub trigger: Option<GridTrigger>,
    pub reference: Option<i128>,
    pub decision_watermark: u64,
    pub last_fill_seq: u64,
    pub working_children: u32,
    pub next_slice: u32,
    pub created_ts_ms: u64,
    pub updated_seq: u64,
    pub terminal_seq: Option<u64>,
    /// Strategy inventory/position tracked by the fill hook (#69b).
    pub filled_qty: i128,
    pub cancelled_qty: i128,
    /// Levels left dormant after a post-only rejection; skipped on resume.
    pub dormant_levels: Vec<u32>,
    /// Durable pending action when a fill/replenishment could not complete.
    pub pending_action: Option<GridPendingAction>,
    /// Last accepted observation decision id (duplicate replay is idempotent).
    pub last_decision_id: Option<u64>,
    /// Deterministic config/risk fingerprint for concentration caps (#69c).
    pub config_fingerprint: u64,
}

/// Snapshot v12 grid record shape (before #69b/#69c fields). Used only by the
/// snapshot decoder; conversion fills new fields with safe defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GridStrategyRecordV12 {
    pub strategy_id: u64,
    pub owner_user_id: UserId,
    pub target: crate::types::TargetId,
    pub client_strategy_id: String,
    pub semantics_version: u32,
    pub status: u8,
    pub fence_target: u8,
    pub halt_reason: Option<u8>,
    pub stop_reason: Option<u8>,
    pub revision: u64,
    pub params: GridParams,
    pub risk: GridRisk,
    pub trigger: Option<GridTrigger>,
    pub reference: Option<i128>,
    pub decision_watermark: u64,
    pub last_fill_seq: u64,
    pub working_children: u32,
    pub next_slice: u32,
    pub created_ts_ms: u64,
    pub updated_seq: u64,
    pub terminal_seq: Option<u64>,
}

impl From<GridStrategyRecordV12> for GridStrategyRecord {
    fn from(value: GridStrategyRecordV12) -> Self {
        let filled_qty = if matches!(value.params.product, 0 | 3) {
            let sell_levels = value
                .reference
                .and_then(|reference| grid_level_layout(&value.params, Some(reference)))
                .map(|levels| {
                    levels
                        .into_iter()
                        .filter(|level| level.side == Some(1))
                        .count() as i128
                })
                .unwrap_or(0);
            value
                .params
                .initial_position
                .saturating_add(value.params.quantity_per_grid.saturating_mul(sell_levels))
        } else {
            value.params.initial_position
        };
        let fingerprint = config_fingerprint(&value.params, &value.risk);
        Self {
            strategy_id: value.strategy_id,
            owner_user_id: value.owner_user_id,
            target: value.target,
            client_strategy_id: value.client_strategy_id,
            semantics_version: value.semantics_version,
            status: value.status,
            fence_target: value.fence_target,
            halt_reason: value.halt_reason,
            stop_reason: value.stop_reason,
            revision: value.revision,
            params: value.params,
            risk: value.risk,
            trigger: value.trigger,
            reference: value.reference,
            decision_watermark: value.decision_watermark,
            last_fill_seq: value.last_fill_seq,
            working_children: value.working_children,
            next_slice: value.next_slice,
            created_ts_ms: value.created_ts_ms,
            updated_seq: value.updated_seq,
            terminal_seq: value.terminal_seq,
            filled_qty,
            cancelled_qty: 0,
            dormant_levels: Vec::new(),
            pending_action: None,
            last_decision_id: None,
            config_fingerprint: fingerprint,
        }
    }
}

impl From<GridStrategyRecord> for GridStrategyRecordV12 {
    fn from(value: GridStrategyRecord) -> Self {
        Self {
            strategy_id: value.strategy_id,
            owner_user_id: value.owner_user_id,
            target: value.target,
            client_strategy_id: value.client_strategy_id,
            semantics_version: value.semantics_version,
            status: value.status,
            fence_target: value.fence_target,
            halt_reason: value.halt_reason,
            stop_reason: value.stop_reason,
            revision: value.revision,
            params: value.params,
            risk: value.risk,
            trigger: value.trigger,
            reference: value.reference,
            decision_watermark: value.decision_watermark,
            last_fill_seq: value.last_fill_seq,
            working_children: value.working_children,
            next_slice: value.next_slice,
            created_ts_ms: value.created_ts_ms,
            updated_seq: value.updated_seq,
            terminal_seq: value.terminal_seq,
        }
    }
}

/// Deterministic fingerprint of immutable parameters and mutable risk fields.
pub fn config_fingerprint(params: &GridParams, risk: &GridRisk) -> u64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"grid-config-v1");
    hasher.update(&[params.product, params.mode, params.spacing]);
    hasher.update(&params.lower_price.to_le_bytes());
    hasher.update(&params.upper_price.to_le_bytes());
    hasher.update(&params.grid_count.to_le_bytes());
    hasher.update(&params.quantity_per_grid.to_le_bytes());
    hasher.update(&params.leverage.to_le_bytes());
    hasher.update(&params.initial_position.to_le_bytes());
    hasher.update(&params.base_asset.to_le_bytes());
    hasher.update(&params.quote_asset.to_le_bytes());
    hasher.update(&params.margin_asset.to_le_bytes());
    hasher.update(&params.price_tick.to_le_bytes());
    hasher.update(&params.qty_step.to_le_bytes());
    hasher.update(&params.fee_buffer_bps.to_le_bytes());
    hasher.update(&params.initial_margin_rate_bps.to_le_bytes());
    hasher.update(&params.min_health_buffer.to_le_bytes());
    hasher.update(&risk.take_profit.unwrap_or(0).to_le_bytes());
    hasher.update(&risk.stop_loss.unwrap_or(0).to_le_bytes());
    hasher.update(&risk.range_action.unwrap_or(0).to_le_bytes());
    hasher.update(&risk.exit_slippage_bps.to_le_bytes());
    let digest = hasher.finalize();
    u64::from_le_bytes(digest.as_bytes()[..8].try_into().expect("8 bytes"))
}

/// Fund summary for one asset inside a strategy sub-account, computed from the
/// authoritative ledger buckets. `held` is already reserved by working child
/// orders; `takeable` is the Available bucket above any unheld reserve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridAssetFunds {
    pub asset: AssetId,
    pub available: i128,
    pub held: i128,
    pub reserved: i128,
    pub takeable: i128,
}

/// Read-only grid projection returned by the ledger query API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridView {
    pub strategy_id: u64,
    pub owner_user_id: UserId,
    pub target: crate::types::TargetId,
    pub client_strategy_id: String,
    pub semantics_version: u32,
    pub status: u8,
    pub fence_target: u8,
    pub stop_reason: Option<u8>,
    pub revision: u64,
    pub params: GridParams,
    pub risk: GridRisk,
    pub trigger: Option<GridTrigger>,
    pub reference: Option<i128>,
    pub decision_watermark: u64,
    pub last_fill_seq: u64,
    pub working_children: u32,
    pub next_slice: u32,
    pub filled_qty: i128,
    pub cancelled_qty: i128,
    pub dormant_levels: Vec<u32>,
    pub pending_action: Option<GridPendingAction>,
    pub last_decision_id: Option<u64>,
    pub config_fingerprint: u64,
    pub created_ts_ms: u64,
    pub updated_seq: u64,
    pub terminal_seq: Option<u64>,
    pub funds: Vec<GridAssetFunds>,
}

/// Grid list projection plus the replicated policy for one user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridListView {
    pub policy: GridPolicy,
    pub grids: Vec<GridView>,
}

/// Paged observer candidate row for one target. Includes only committed state
/// needed to evaluate start-trigger, TP/SL and range predicates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridDecisionCandidate {
    pub strategy_id: u64,
    pub owner_user_id: UserId,
    pub target: crate::types::TargetId,
    pub symbol_id: u32,
    pub status: u8,
    pub revision: u64,
    pub params: GridParams,
    pub risk: GridRisk,
    pub trigger: Option<GridTrigger>,
    pub reference: Option<i128>,
    pub decision_watermark: u64,
    pub last_decision_id: Option<u64>,
    pub pending_action: Option<GridPendingAction>,
}

/// One deterministic observation decision ready for `ApplyGridObservationWithEvidence`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridObservationDecision {
    pub user: UserId,
    pub strategy_id: u64,
    pub decision_id: u64,
    pub epoch: u64,
    pub revision: u64,
    pub kind: u8,
    pub price: Fixed,
    pub source: u8,
    pub evidence: String,
}

/// Cursor-paged candidate response ordered by strategy id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridCandidatePage {
    pub policy: GridPolicy,
    pub candidates: Vec<GridDecisionCandidate>,
    pub next_after_strategy_id: Option<u64>,
}

/// Audit record for a parent↔strategy internal transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridTransferRecord {
    pub strategy_id: u64,
    pub owner_user_id: UserId,
    pub direction: u8,
    pub asset: AssetId,
    pub amount: i128,
    pub client_transfer_id_hash: u64,
    pub seq: u64,
}

/// Converts a raw 18-scale integer to a `grid-core` fixed value.
pub const fn fx(raw: i128) -> CoreFixed {
    CoreFixed::from_raw(raw)
}

/// Converts a `grid-core` fixed value to its raw 18-scale integer.
pub const fn raw(value: CoreFixed) -> i128 {
    value.raw()
}

/// Maps a product byte to `grid-core::Product` (`0` spot, `1` perp, `2` delivery).
pub fn core_product(code: u8) -> Option<matchengine_grid_core::types::Product> {
    match code {
        0 => Some(matchengine_grid_core::types::Product::Spot),
        1 => Some(matchengine_grid_core::types::Product::Perpetual),
        2 => Some(matchengine_grid_core::types::Product::Delivery),
        3 => Some(matchengine_grid_core::types::Product::ForEx),
        _ => None,
    }
}

/// Maps a mode byte to `grid-core::Mode` (`0` long, `1` short, `2` neutral).
pub fn core_mode(code: u8) -> Option<matchengine_grid_core::types::Mode> {
    match code {
        0 => Some(matchengine_grid_core::types::Mode::Long),
        1 => Some(matchengine_grid_core::types::Mode::Short),
        2 => Some(matchengine_grid_core::types::Mode::Neutral),
        _ => None,
    }
}

/// Maps a spacing byte to `grid-core::Spacing` (`0` arithmetic, `1` geometric).
pub fn core_spacing(code: u8) -> Option<matchengine_grid_core::types::Spacing> {
    match code {
        0 => Some(matchengine_grid_core::types::Spacing::Arithmetic),
        1 => Some(matchengine_grid_core::types::Spacing::Geometric),
        _ => None,
    }
}

/// Maps a range-action byte to `grid-core::RangeAction` (`0` pause, `1` close).
pub fn core_range_action(code: u8) -> Option<matchengine_grid_core::types::RangeAction> {
    match code {
        0 => Some(matchengine_grid_core::types::RangeAction::Pause),
        1 => Some(matchengine_grid_core::types::RangeAction::Close),
        _ => None,
    }
}

/// Builds the pure `grid-core::GridParams` from a replicated parameter snapshot.
pub fn core_params(
    params: &GridParams,
    risk: &GridRisk,
    reference: Option<i128>,
    trigger: Option<GridTrigger>,
) -> Option<matchengine_grid_core::types::GridParams> {
    Some(matchengine_grid_core::types::GridParams {
        product: core_product(params.product)?,
        mode: core_mode(params.mode)?,
        lower_price: fx(params.lower_price),
        upper_price: fx(params.upper_price),
        grid_count: params.grid_count,
        spacing: core_spacing(params.spacing)?,
        quantity_per_grid: fx(params.quantity_per_grid),
        leverage: params.leverage,
        initial_position: fx(params.initial_position),
        reference_price: reference.map(fx),
        start_trigger: match trigger {
            None => None,
            Some(t) => Some(matchengine_grid_core::types::Trigger {
                price: fx(t.price),
                direction: match t.direction {
                    TRIGGER_ABOVE => matchengine_grid_core::types::TriggerDirection::Above,
                    TRIGGER_BELOW => matchengine_grid_core::types::TriggerDirection::Below,
                    _ => return None,
                },
            }),
        },
        take_profit: risk.take_profit.map(fx),
        stop_loss: risk.stop_loss.map(fx),
        range_action: match risk.range_action {
            None => None,
            Some(code) => Some(core_range_action(code)?),
        },
    })
}

/// Builds the normalized product rule set from a replicated parameter snapshot.
pub fn core_rules(params: &GridParams) -> matchengine_grid_core::types::ProductRules {
    matchengine_grid_core::types::ProductRules {
        base_asset: matchengine_grid_core::types::AssetId(params.base_asset as u64),
        quote_asset: matchengine_grid_core::types::AssetId(params.quote_asset as u64),
        margin_asset: matchengine_grid_core::types::AssetId(params.margin_asset as u64),
        price_tick: fx(params.price_tick),
        qty_step: fx(params.qty_step),
        transfer_step: fx(params.transfer_step),
        min_qty: fx(params.min_qty),
        max_grid_count: params.max_grid_count,
        allow_short: params.allow_short,
        allow_cross_zero: params.allow_cross_zero,
        max_leverage: params.max_leverage,
        fee_buffer_bps: params.fee_buffer_bps,
        initial_margin_rate_bps: params.initial_margin_rate_bps,
        min_health_buffer: fx(params.min_health_buffer),
    }
}

/// Encodes a `grid-core` status as a persisted byte.
pub fn status_code(status: matchengine_grid_core::types::GridStatus) -> u8 {
    use matchengine_grid_core::types::GridStatus as S;
    match status {
        S::Armed => 0,
        S::Active => 1,
        S::Paused => 2,
        S::Stopping => 3,
        S::Stopped => 4,
        S::Completed => 5,
        S::Liquidated => 6,
        S::Expired => 7,
        S::Failed => 8,
    }
}

/// Decodes a persisted status byte, returning `None` for unknown values.
pub fn status_from(code: u8) -> Option<matchengine_grid_core::types::GridStatus> {
    use matchengine_grid_core::types::GridStatus as S;
    match code {
        0 => Some(S::Armed),
        1 => Some(S::Active),
        2 => Some(S::Paused),
        3 => Some(S::Stopping),
        4 => Some(S::Stopped),
        5 => Some(S::Completed),
        6 => Some(S::Liquidated),
        7 => Some(S::Expired),
        8 => Some(S::Failed),
        _ => None,
    }
}

/// Encodes a `grid-core::FenceTarget` as a persisted byte.
pub fn fence_code(target: matchengine_grid_core::types::FenceTarget) -> u8 {
    use matchengine_grid_core::types::FenceTarget as F;
    match target {
        F::None => FENCE_NONE,
        F::Pause => FENCE_PAUSE,
        F::Stop => FENCE_STOP,
        F::Close => FENCE_CLOSE,
    }
}

/// Decodes a persisted fence-target byte.
pub fn fence_from(code: u8) -> Option<matchengine_grid_core::types::FenceTarget> {
    use matchengine_grid_core::types::FenceTarget as F;
    match code {
        FENCE_NONE => Some(F::None),
        FENCE_PAUSE => Some(F::Pause),
        FENCE_STOP => Some(F::Stop),
        FENCE_CLOSE => Some(F::Close),
        _ => None,
    }
}

/// Encodes a `grid-core::StopReason` as a persisted byte.
pub fn reason_code(reason: matchengine_grid_core::types::StopReason) -> u8 {
    use matchengine_grid_core::types::StopReason as R;
    match reason {
        R::Triggered => 0,
        R::Resumed => 1,
        R::CancelledBeforeTrigger => 2,
        R::UserPause => 3,
        R::UserStop => 4,
        R::UserClose => 5,
        R::TakeProfit => 6,
        R::StopLoss => 7,
        R::RangeExit => 8,
        R::RiskReplenishBlocked => 9,
        R::OrderLimitBacklog => 10,
        R::ChildMissing => 11,
        R::Liquidation => 12,
        R::Expiry => 13,
        R::MarketHours => 14,
        R::Operator => 15,
        R::InsufficientFunds => 16,
        R::ReferenceOutOfRange => 17,
        R::PostOnlyRejected => 18,
    }
}

/// Decodes a persisted reason byte.
pub fn reason_from(code: u8) -> Option<matchengine_grid_core::types::StopReason> {
    use matchengine_grid_core::types::StopReason as R;
    match code {
        0 => Some(R::Triggered),
        1 => Some(R::Resumed),
        2 => Some(R::CancelledBeforeTrigger),
        3 => Some(R::UserPause),
        4 => Some(R::UserStop),
        5 => Some(R::UserClose),
        6 => Some(R::TakeProfit),
        7 => Some(R::StopLoss),
        8 => Some(R::RangeExit),
        9 => Some(R::RiskReplenishBlocked),
        10 => Some(R::OrderLimitBacklog),
        11 => Some(R::ChildMissing),
        12 => Some(R::Liquidation),
        13 => Some(R::Expiry),
        14 => Some(R::MarketHours),
        15 => Some(R::Operator),
        16 => Some(R::InsufficientFunds),
        17 => Some(R::ReferenceOutOfRange),
        18 => Some(R::PostOnlyRejected),
        _ => None,
    }
}

/// Maps a `grid-core` side to the ledger's engine order side.
pub fn order_side(side: matchengine_grid_core::types::Side) -> OrderSide {
    match side {
        matchengine_grid_core::types::Side::Buy => OrderSide::Buy,
        matchengine_grid_core::types::Side::Sell => OrderSide::Sell,
    }
}

/// Maps a ledger `AccountKey` bucket to a strategy bucket label for diagnostics.
pub const fn bucket_label(bucket: Bucket) -> &'static str {
    match bucket {
        Bucket::Available => "available",
        Bucket::Held => "held",
    }
}

/// Strategy owner identity extracted from an `AccountOwner::Strategy`.
pub fn strategy_owner(owner: &crate::state::AccountOwner) -> Option<(UserId, u64)> {
    match owner {
        crate::state::AccountOwner::Strategy { user, strategy_id } => Some((*user, *strategy_id)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use matchengine_grid_core::types::{FenceTarget, GridStatus, Side, StopReason};

    fn params() -> GridParams {
        GridParams {
            product: 3, // ForEx EUR/USD
            mode: 0,
            lower_price: matchengine_grid_core::SCALE * 108 / 100,
            upper_price: matchengine_grid_core::SCALE * 112 / 100,
            grid_count: 8,
            spacing: 0,
            quantity_per_grid: matchengine_grid_core::SCALE * 1_000,
            leverage: 1,
            initial_position: 0,
            base_asset: 10,  // EUR
            quote_asset: 20, // USD
            margin_asset: 20,
            price_tick: matchengine_grid_core::SCALE / 10_000, // 1 pip
            qty_step: matchengine_grid_core::SCALE * 1_000,    // 1 mini lot
            transfer_step: matchengine_grid_core::SCALE / 100, // 0.01 currency unit
            min_qty: matchengine_grid_core::SCALE * 1_000,
            max_grid_count: 200,
            allow_short: false,
            allow_cross_zero: false,
            max_leverage: 10,
            fee_buffer_bps: 10,
            initial_margin_rate_bps: 1_000,
            min_health_buffer: 0,
        }
    }

    #[test]
    fn fixed_conversions_are_lossless() {
        assert_eq!(raw(fx(-12345)), -12345);
        assert_eq!(
            fx(matchengine_grid_core::SCALE).raw(),
            matchengine_grid_core::SCALE
        );
    }

    #[test]
    fn product_mode_spacing_and_range_mappings() {
        assert_eq!(
            core_product(0),
            Some(matchengine_grid_core::types::Product::Spot)
        );
        assert_eq!(
            core_product(1),
            Some(matchengine_grid_core::types::Product::Perpetual)
        );
        assert_eq!(
            core_product(2),
            Some(matchengine_grid_core::types::Product::Delivery)
        );
        assert_eq!(
            core_product(3),
            Some(matchengine_grid_core::types::Product::ForEx)
        );
        assert_eq!(core_product(9), None);
        assert_eq!(core_mode(0), Some(matchengine_grid_core::types::Mode::Long));
        assert_eq!(
            core_mode(1),
            Some(matchengine_grid_core::types::Mode::Short)
        );
        assert_eq!(
            core_mode(2),
            Some(matchengine_grid_core::types::Mode::Neutral)
        );
        assert_eq!(core_mode(9), None);
        assert_eq!(
            core_spacing(0),
            Some(matchengine_grid_core::types::Spacing::Arithmetic)
        );
        assert_eq!(
            core_spacing(1),
            Some(matchengine_grid_core::types::Spacing::Geometric)
        );
        assert_eq!(core_spacing(9), None);
        assert_eq!(
            core_range_action(0),
            Some(matchengine_grid_core::types::RangeAction::Pause)
        );
        assert_eq!(
            core_range_action(1),
            Some(matchengine_grid_core::types::RangeAction::Close)
        );
        assert_eq!(core_range_action(9), None);
    }

    #[test]
    fn core_params_and_rules_cover_optional_fields_and_errors() {
        let p = params();
        let risk = GridRisk {
            take_profit: Some(matchengine_grid_core::SCALE * 108),
            stop_loss: Some(matchengine_grid_core::SCALE * 92),
            range_action: Some(1),
            exit_slippage_bps: 50,
        };
        let trigger = GridTrigger {
            price: matchengine_grid_core::SCALE * 99,
            direction: TRIGGER_ABOVE,
        };
        let core = core_params(&p, &risk, None, Some(trigger)).unwrap();
        assert_eq!(core.grid_count, 8);
        assert!(core.start_trigger.is_some());
        assert_eq!(
            core.range_action,
            Some(matchengine_grid_core::types::RangeAction::Close)
        );
        let rules = core_rules(&p);
        assert_eq!(rules.fee_buffer_bps, 10);
        assert_eq!(
            core_params(
                &p,
                &risk,
                None,
                Some(GridTrigger {
                    price: 1,
                    direction: 7
                })
            ),
            None
        );
        let mut bad = p.clone();
        bad.product = 9;
        assert_eq!(core_params(&bad, &risk, None, None), None);
        let mut bad = p.clone();
        bad.mode = 9;
        assert_eq!(core_params(&bad, &risk, None, None), None);
        let mut bad = p.clone();
        bad.spacing = 9;
        assert_eq!(core_params(&bad, &risk, None, None), None);
        let bad_risk = GridRisk {
            range_action: Some(9),
            ..risk
        };
        assert_eq!(core_params(&p, &bad_risk, None, None), None);
    }

    #[test]
    fn status_fence_reason_and_side_round_trip() {
        for status in [
            GridStatus::Armed,
            GridStatus::Active,
            GridStatus::Paused,
            GridStatus::Stopping,
            GridStatus::Stopped,
            GridStatus::Completed,
            GridStatus::Liquidated,
            GridStatus::Expired,
            GridStatus::Failed,
        ] {
            assert_eq!(status_from(status_code(status)), Some(status));
        }
        assert_eq!(status_from(99), None);
        for target in [
            FenceTarget::None,
            FenceTarget::Pause,
            FenceTarget::Stop,
            FenceTarget::Close,
        ] {
            assert_eq!(fence_from(fence_code(target)), Some(target));
        }
        assert_eq!(fence_from(99), None);
        for reason in [
            StopReason::Triggered,
            StopReason::Resumed,
            StopReason::CancelledBeforeTrigger,
            StopReason::UserPause,
            StopReason::UserStop,
            StopReason::UserClose,
            StopReason::TakeProfit,
            StopReason::StopLoss,
            StopReason::RangeExit,
            StopReason::RiskReplenishBlocked,
            StopReason::OrderLimitBacklog,
            StopReason::ChildMissing,
            StopReason::Liquidation,
            StopReason::Expiry,
            StopReason::MarketHours,
            StopReason::Operator,
            StopReason::InsufficientFunds,
            StopReason::ReferenceOutOfRange,
            StopReason::PostOnlyRejected,
        ] {
            assert_eq!(reason_from(reason_code(reason)), Some(reason));
        }
        assert_eq!(reason_from(99), None);
        assert_eq!(order_side(Side::Buy), OrderSide::Buy);
        assert_eq!(order_side(Side::Sell), OrderSide::Sell);
        assert_eq!(bucket_label(Bucket::Available), "available");
        assert_eq!(bucket_label(Bucket::Held), "held");
        assert_eq!(
            strategy_owner(&crate::state::AccountOwner::Strategy {
                user: 7,
                strategy_id: 3
            }),
            Some((7, 3))
        );
        assert_eq!(strategy_owner(&crate::state::AccountOwner::User(7)), None);
    }
    #[test]
    fn grid_close_ids_are_separate_from_children_and_manual_namespaces() {
        let first = grid_close_order_id(9, 1);
        let second = grid_close_order_id(9, 2);
        assert!(is_grid_close_order(first));
        assert!(is_grid_close_order(second));
        assert_ne!(first, second);
        assert_ne!(first, grid_order_id(9, 4, 7));
        assert_eq!(decode_grid_order_id(first), None);
        assert_eq!(grid_close_hold_id(first), first ^ GRID_HOLD_NAMESPACE);
        assert!(!is_grid_close_order(grid_order_id(9, 4, 7)));
        let manual = (1u128 << 127) | first;
        assert!(!is_grid_close_order(manual));
    }

    #[test]
    fn grid_child_ids_round_trip_and_reject_manual_namespaces() {
        let order_id = grid_order_id(9, 4, 7);
        assert_eq!(decode_grid_order_id(order_id), Some((9, 4, 7)));
        assert_eq!(
            grid_child_identity(order_id, grid_hold_id(9, 4, 7)),
            Some((9, 4, 7))
        );
        assert_eq!(grid_child_identity(order_id, order_id), None);
        // A random hashed manual id with top bits set is not a grid child.
        let manual = (1u128 << 127) | GRID_ORDER_NAMESPACE | order_id;
        assert_eq!(decode_grid_order_id(manual), None);
    }

    #[test]
    fn grid_level_layout_rebuilds_sides_and_supports_armed_grids() {
        use matchengine_grid_core::SCALE;
        let params = GridParams {
            product: 0,
            mode: 0,
            lower_price: SCALE * 129_800 / 100_000,
            upper_price: SCALE * 130_200 / 100_000,
            grid_count: 8,
            spacing: 0,
            quantity_per_grid: SCALE * 769 / 100,
            leverage: 1,
            initial_position: 0,
            base_asset: 1,
            quote_asset: 2,
            margin_asset: 2,
            price_tick: SCALE / 100_000,
            qty_step: SCALE / 100,
            transfer_step: SCALE / 100,
            min_qty: SCALE / 100,
            max_grid_count: 200,
            allow_short: false,
            allow_cross_zero: false,
            max_leverage: 1,
            fee_buffer_bps: 2,
            initial_margin_rate_bps: 0,
            min_health_buffer: 0,
        };
        let levels = grid_level_layout(&params, Some(SCALE * 130_000 / 100_000)).unwrap();
        assert_eq!(levels.len(), 8);
        assert!(levels.iter().any(|level| level.side == Some(0)));
        assert!(levels.iter().any(|level| level.side == Some(1)));
        let armed = grid_level_layout(&params, None).unwrap();
        assert_eq!(armed.len(), 8);
        assert!(armed.iter().all(|level| level.side.is_none()));
    }
    #[test]
    fn v12_record_conversion_rebuilds_spot_initial_inventory() {
        let base = GridParams {
            product: 0,
            mode: 0,
            lower_price: matchengine_grid_core::SCALE * 129_800 / 100_000,
            upper_price: matchengine_grid_core::SCALE * 130_200 / 100_000,
            grid_count: 8,
            spacing: 0,
            quantity_per_grid: matchengine_grid_core::SCALE * 769 / 100,
            leverage: 1,
            initial_position: 0,
            base_asset: 1,
            quote_asset: 2,
            margin_asset: 2,
            price_tick: matchengine_grid_core::SCALE / 100_000,
            qty_step: matchengine_grid_core::SCALE / 100,
            transfer_step: matchengine_grid_core::SCALE / 100,
            min_qty: matchengine_grid_core::SCALE / 100,
            max_grid_count: 200,
            allow_short: false,
            allow_cross_zero: false,
            max_leverage: 1,
            fee_buffer_bps: 2,
            initial_margin_rate_bps: 0,
            min_health_buffer: 0,
        };
        let record = GridStrategyRecordV12 {
            strategy_id: 1,
            owner_user_id: 7,
            target: 1,
            client_strategy_id: "g1".to_string(),
            semantics_version: 1,
            status: STATUS_ACTIVE,
            fence_target: FENCE_NONE,
            halt_reason: None,
            stop_reason: Some(reason_code(StopReason::Triggered)),
            revision: 1,
            params: base.clone(),
            risk: GridRisk::default(),
            trigger: None,
            reference: Some(matchengine_grid_core::SCALE * 130_000 / 100_000),
            decision_watermark: 0,
            last_fill_seq: 0,
            working_children: 8,
            next_slice: 9,
            created_ts_ms: 0,
            updated_seq: 0,
            terminal_seq: None,
        };
        let converted: GridStrategyRecord = record.into();
        assert_eq!(
            converted.filled_qty,
            base.quantity_per_grid * 4,
            "four sell levels seed spot inventory"
        );
        let mut armed = base;
        armed.product = 0;
        let armed_record = GridStrategyRecordV12 {
            strategy_id: 2,
            owner_user_id: 7,
            target: 1,
            client_strategy_id: "g2".to_string(),
            semantics_version: 1,
            status: STATUS_ARMED,
            fence_target: FENCE_NONE,
            halt_reason: None,
            stop_reason: None,
            revision: 1,
            params: armed,
            risk: GridRisk::default(),
            trigger: Some(GridTrigger {
                price: matchengine_grid_core::SCALE * 130_000 / 100_000,
                direction: TRIGGER_ABOVE,
            }),
            reference: None,
            decision_watermark: 0,
            last_fill_seq: 0,
            working_children: 0,
            next_slice: 1,
            created_ts_ms: 0,
            updated_seq: 0,
            terminal_seq: None,
        };
        assert_eq!(GridStrategyRecord::from(armed_record).filled_qty, 0);
    }
}
