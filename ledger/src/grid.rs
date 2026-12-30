//! Postcard grid payload types and pure conversions to `grid-core`.
//!
//! All prices/quantities are 18-scale `i128` raw integers, matching the engine's
//! `Fixed` representation without introducing a second decimal format.

use matchengine_grid_core::Fixed as CoreFixed;
use serde::{Deserialize, Serialize};

use crate::state::Bucket;
use crate::types::{AssetId, OrderSide, UserId};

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

/// Observation kind encoding.
pub const OBS_START_TRIGGER: u8 = 0;
pub const OBS_TAKE_PROFIT: u8 = 1;
pub const OBS_STOP_LOSS: u8 = 2;
pub const OBS_RANGE_EXIT: u8 = 3;

/// Transfer direction encoding.
pub const TRANSFER_ADD: u8 = 0;
pub const TRANSFER_TAKE: u8 = 1;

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
}

impl Default for GridPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            max_grids_per_user: 10,
            max_children_per_grid: 200,
            max_active_grids: 10_000,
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
}
