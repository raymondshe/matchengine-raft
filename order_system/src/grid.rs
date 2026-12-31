//! Grid trading JSON projections for the spot grid MVP.
//!
//! Grids run on existing spot targets (for example GBP/USD and SPYI/USD). The
//! target's replicated symbol config supplies base/quote asset ids, price tick
//! and lot step; nothing about the pair is hardcoded here.

use matchengine_ledger::grid::GridAssetFunds;
use matchengine_ledger::grid::GridListView;
use matchengine_ledger::grid::GridPolicy;
use matchengine_ledger::grid::GridTransferRecord;
use matchengine_ledger::grid::GridView;
use matchengine_ledger::types::OrderSide;
use matchengine_ledger::types::OrderView;
use matchengine_raft::order_book::Fixed;

use crate::history_projection::ProjectedFillRow;
use serde::Deserialize;
use serde::Serialize;

/// Inclusive lower and exclusive upper order ids covering one strategy's
/// deterministic grid children. The ledger encodes the strategy id in the
/// 40-bit field below the grid namespace bit; anything wider cannot decode and
/// therefore owns no child orders.
pub fn grid_order_id_bounds(strategy_id: u64) -> Option<(u128, u128)> {
    if strategy_id >> 40 != 0 {
        return None;
    }
    let lower = matchengine_ledger::grid::GRID_ORDER_NAMESPACE | ((strategy_id as u128) << 80);
    Some((lower, lower + (1u128 << 80)))
}

/// One grid strategy as returned by `GET /api/v1/grids` and create/action routes.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct GridJson {
    pub strategy_id: u64,
    pub user_id: u64,
    pub target: String,
    pub ledger_target: u64,
    pub client_strategy_id: String,
    pub symbol: String,
    pub base_asset: String,
    pub quote_asset: String,
    pub product: String,
    pub mode: String,
    pub spacing: String,
    pub lower_price: Fixed,
    pub upper_price: Fixed,
    pub grid_count: u32,
    pub quantity_per_grid: Fixed,
    pub leverage: u32,
    pub reference_price: Option<Fixed>,
    pub status: String,
    pub fence_target: String,
    pub stop_reason: Option<String>,
    pub revision: u64,
    pub take_profit_price: Option<Fixed>,
    pub stop_loss_price: Option<Fixed>,
    pub start_trigger_price: Option<Fixed>,
    pub start_trigger_direction: Option<String>,
    pub range_action: Option<String>,
    pub working_children: u32,
    pub filled_qty: Fixed,
    pub cancelled_qty: Fixed,
    pub dormant_levels: Vec<u32>,
    pub pending_action: Option<GridPendingActionJson>,
    pub last_decision_id: Option<u64>,
    pub config_fingerprint: String,
    pub funds: Vec<GridFundsJson>,
    pub created_ts_ms: u64,
    pub updated_seq: u64,
    pub terminal_seq: Option<u64>,
}

/// Durable replenishment/activation pending action exposed on grid detail.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct GridPendingActionJson {
    pub kind: String,
    pub reason: String,
    pub revision: u64,
    pub level: Option<u32>,
    pub side: Option<String>,
    pub qty: Fixed,
    pub price: Fixed,
    pub fill_seq: u64,
}

/// Per-asset strategy funds.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct GridFundsJson {
    pub asset: String,
    pub available: Fixed,
    pub held: Fixed,
    pub reserved: Fixed,
    pub takeable: Fixed,
}

/// Symbol/rule metadata and suggested create-form defaults for one spot target.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct GridTargetJson {
    pub target: String,
    pub symbol: String,
    pub display_symbol: String,
    pub base_asset: String,
    pub quote_asset: String,
    pub base_asset_id: u32,
    pub quote_asset_id: u32,
    pub price_tick: Fixed,
    pub price_decimals: u8,
    pub quantity_step: Fixed,
    pub quantity_decimals: u8,
    pub phase: String,
    pub suggested_lower: Option<Fixed>,
    pub suggested_upper: Option<Fixed>,
    pub suggested_reference: Option<Fixed>,
    pub suggested_quantity: Option<Fixed>,
}

/// Policy plus the user's grids and target metadata.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct GridListJson {
    pub policy: GridPolicyJson,
    pub target: Option<GridTargetJson>,
    pub grids: Vec<GridJson>,
    pub seq: u64,
}

/// Replicated operator policy.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct GridPolicyJson {
    pub enabled: bool,
    pub max_grids_per_user: u32,
    pub max_children_per_grid: u32,
    pub max_active_grids: u32,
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

impl From<&GridPolicy> for GridPolicyJson {
    fn from(policy: &GridPolicy) -> Self {
        Self {
            enabled: policy.enabled,
            max_grids_per_user: policy.max_grids_per_user,
            max_children_per_grid: policy.max_children_per_grid,
            max_active_grids: policy.max_active_grids,
            max_grids_per_symbol: policy.max_grids_per_symbol,
            max_same_fingerprint: policy.max_same_fingerprint,
            max_trigger_bucket: policy.max_trigger_bucket,
            max_tp_sl_bucket: policy.max_tp_sl_bucket,
            price_bucket_ticks: policy.price_bucket_ticks,
            max_grid_children_per_user: policy.max_grid_children_per_user,
            max_grid_children_per_symbol: policy.max_grid_children_per_symbol,
            reserved_risk_slots: policy.reserved_risk_slots,
            entries_enabled: policy.entries_enabled,
        }
    }
}

/// Request body for `POST /api/v1/grids`.
#[derive(Clone, Debug, Deserialize)]
pub struct GridCreateRequest {
    #[serde(default)]
    pub target: String,
    pub user_id: u64,
    #[serde(default)]
    pub client_strategy_id: Option<String>,
    #[serde(default)]
    pub symbol: Option<String>,
    pub lower_price: Fixed,
    pub upper_price: Fixed,
    pub grid_count: u32,
    pub quantity_per_grid: Fixed,
    #[serde(default)]
    pub reference_price: Option<Fixed>,
    #[serde(default)]
    pub start_trigger_price: Option<Fixed>,
    #[serde(default)]
    pub start_trigger_direction: Option<String>,
    #[serde(default)]
    pub take_profit_price: Option<Fixed>,
    #[serde(default)]
    pub stop_loss_price: Option<Fixed>,
    #[serde(default)]
    pub range_action: Option<String>,
}

/// Request body for grid lifecycle actions.
#[derive(Clone, Debug, Deserialize)]
pub struct GridActionRequest {
    #[serde(default)]
    pub target: String,
    pub user_id: u64,
    #[serde(default)]
    pub client_command_id: Option<String>,
}

/// Request body for `PATCH /api/v1/grids/{strategy_id}`. Risk fields use a
/// double option so an omitted field is unchanged while an explicit `null`
/// clears it.
#[derive(Clone, Debug, Deserialize)]
pub struct GridRiskUpdateRequest {
    #[serde(default)]
    pub target: String,
    pub user_id: u64,
    pub expected_revision: u64,
    #[serde(default, deserialize_with = "deserialize_explicit_null")]
    pub take_profit_price: Option<Option<Fixed>>,
    #[serde(default, deserialize_with = "deserialize_explicit_null")]
    pub stop_loss_price: Option<Option<Fixed>>,
    #[serde(default, deserialize_with = "deserialize_explicit_null")]
    pub range_action: Option<Option<String>>,
}

fn deserialize_explicit_null<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Request body for live add/take funds.
#[derive(Clone, Debug, Deserialize)]
pub struct GridTransferRequest {
    #[serde(default)]
    pub target: String,
    pub user_id: u64,
    pub asset: String,
    pub amount: Fixed,
    #[serde(default)]
    pub client_transfer_id: Option<String>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

/// Request body for `POST /api/v1/grids/policy`.
#[derive(Clone, Debug, Deserialize)]
pub struct GridPolicyRequest {
    #[serde(default)]
    pub user_id: Option<u64>,
    pub enabled: bool,
    #[serde(default = "default_max_grids_per_user")]
    pub max_grids_per_user: u32,
    #[serde(default = "default_max_children_per_grid")]
    pub max_children_per_grid: u32,
    #[serde(default = "default_max_active_grids")]
    pub max_active_grids: u32,
    #[serde(default = "default_max_grids_per_symbol")]
    pub max_grids_per_symbol: u32,
    #[serde(default = "default_max_same_fingerprint")]
    pub max_same_fingerprint: u32,
    #[serde(default = "default_max_trigger_bucket")]
    pub max_trigger_bucket: u32,
    #[serde(default = "default_max_tp_sl_bucket")]
    pub max_tp_sl_bucket: u32,
    #[serde(default = "default_price_bucket_ticks")]
    pub price_bucket_ticks: u32,
    #[serde(default = "default_max_grid_children_per_user")]
    pub max_grid_children_per_user: u32,
    #[serde(default = "default_max_grid_children_per_symbol")]
    pub max_grid_children_per_symbol: u32,
    #[serde(default = "default_reserved_risk_slots")]
    pub reserved_risk_slots: u32,
    #[serde(default = "default_entries_enabled")]
    pub entries_enabled: bool,
    #[serde(default)]
    pub target: String,
}

fn default_max_grids_per_user() -> u32 {
    10
}
fn default_max_children_per_grid() -> u32 {
    200
}
fn default_max_active_grids() -> u32 {
    10_000
}
fn default_max_grids_per_symbol() -> u32 {
    200
}
fn default_max_same_fingerprint() -> u32 {
    32
}
fn default_max_trigger_bucket() -> u32 {
    64
}
fn default_max_tp_sl_bucket() -> u32 {
    64
}
fn default_price_bucket_ticks() -> u32 {
    100
}
fn default_max_grid_children_per_user() -> u32 {
    2_000
}
fn default_max_grid_children_per_symbol() -> u32 {
    1_000
}
fn default_reserved_risk_slots() -> u32 {
    8
}
fn default_entries_enabled() -> bool {
    true
}

/// Resolves a user-supplied asset name (base/quote code or numeric id) against
/// the target's actual symbol assets.
pub fn resolve_grid_asset(
    value: &str,
    base_code: &str,
    base_id: u32,
    quote_code: &str,
    quote_id: u32,
) -> Result<u32, String> {
    let normalized = value.trim().to_ascii_uppercase();
    if normalized == base_code.to_ascii_uppercase() || normalized == base_id.to_string() {
        return Ok(base_id);
    }
    if normalized == quote_code.to_ascii_uppercase() || normalized == quote_id.to_string() {
        return Ok(quote_id);
    }
    Err(format!(
        "asset {value:?} is not part of this symbol (expected {base_code} or {quote_code})"
    ))
}

/// Maps a strategy asset id to the target's base/quote code.
pub fn asset_code(
    asset: u32,
    base_id: u32,
    base_code: &str,
    quote_id: u32,
    quote_code: &str,
) -> String {
    if asset == base_id {
        base_code.to_string()
    } else if asset == quote_id {
        quote_code.to_string()
    } else {
        format!("asset:{asset}")
    }
}

/// Maps a strategy status byte to a stable API string.
pub fn status_name(code: u8) -> &'static str {
    match code {
        0 => "armed",
        1 => "active",
        2 => "paused",
        3 => "stopping",
        4 => "stopped",
        5 => "completed",
        6 => "liquidated",
        7 => "expired",
        8 => "failed",
        _ => "unknown",
    }
}

/// Maps a fence target byte to a stable API string.
pub fn fence_name(code: u8) -> &'static str {
    match code {
        0 => "none",
        1 => "pause",
        2 => "stop",
        3 => "close",
        _ => "unknown",
    }
}

/// Maps a stop reason byte to a stable API string.
pub fn reason_name(code: u8) -> &'static str {
    match code {
        0 => "triggered",
        1 => "resumed",
        2 => "cancelled_before_trigger",
        3 => "user_pause",
        4 => "user_stop",
        5 => "user_close",
        6 => "take_profit",
        7 => "stop_loss",
        8 => "range_exit",
        9 => "risk_replenish_blocked",
        10 => "order_limit_backlog",
        11 => "child_missing",
        12 => "liquidation",
        13 => "expiry",
        14 => "market_hours",
        15 => "operator",
        16 => "insufficient_funds",
        17 => "reference_out_of_range",
        18 => "post_only_rejected",
        _ => "unknown",
    }
}

fn mode_name(code: u8) -> &'static str {
    match code {
        0 => "long",
        1 => "short",
        2 => "neutral",
        _ => "unknown",
    }
}

fn spacing_name(code: u8) -> &'static str {
    match code {
        0 => "arithmetic",
        1 => "geometric",
        _ => "unknown",
    }
}

fn product_name(code: u8) -> String {
    match code {
        0 => "spot".to_string(),
        1 => "perpetual".to_string(),
        2 => "delivery".to_string(),
        3 => "forex".to_string(),
        other => format!("product:{other}"),
    }
}

fn range_action_by_name(name: Option<&str>) -> Result<Option<u8>, String> {
    match name {
        None | Some("") | Some("pause") => Ok(Some(0)),
        Some("close") => Ok(Some(1)),
        Some(other) => Err(format!(
            "unsupported range_action {other:?}; expected pause or close"
        )),
    }
}

fn range_action_name(code: Option<u8>) -> Option<String> {
    code.map(|value| match value {
        0 => "pause".to_string(),
        1 => "close".to_string(),
        _ => "unknown".to_string(),
    })
}

/// Returns the `takeable` amount reported by the ledger view.
pub fn takeable_funds(funds: &GridAssetFunds) -> Fixed {
    Fixed::from_raw(funds.takeable).max(Fixed::ZERO)
}

/// Metadata needed to project one ledger grid into API JSON.
#[derive(Clone, Debug)]
pub struct GridSymbolView {
    pub target: String,
    pub symbol: String,
    pub display_symbol: String,
    pub base_asset: String,
    pub quote_asset: String,
    pub base_asset_id: u32,
    pub quote_asset_id: u32,
}

/// Converts a ledger grid view to the API projection.
pub fn grid_json(view: &GridView, info: &GridSymbolView) -> GridJson {
    let fx = Fixed::from_raw;
    GridJson {
        strategy_id: view.strategy_id,
        user_id: view.owner_user_id,
        target: info.target.clone(),
        ledger_target: view.target,
        client_strategy_id: view.client_strategy_id.clone(),
        symbol: info.display_symbol.clone(),
        base_asset: info.base_asset.clone(),
        quote_asset: info.quote_asset.clone(),
        product: product_name(view.params.product),
        mode: mode_name(view.params.mode).to_string(),
        spacing: spacing_name(view.params.spacing).to_string(),
        lower_price: fx(view.params.lower_price),
        upper_price: fx(view.params.upper_price),
        grid_count: view.params.grid_count,
        quantity_per_grid: fx(view.params.quantity_per_grid),
        leverage: view.params.leverage,
        reference_price: view.reference.map(fx),
        status: status_name(view.status).to_string(),
        fence_target: fence_name(view.fence_target).to_string(),
        stop_reason: view.stop_reason.map(|code| reason_name(code).to_string()),
        revision: view.revision,
        take_profit_price: view.risk.take_profit.map(fx),
        stop_loss_price: view.risk.stop_loss.map(fx),
        start_trigger_price: view.trigger.map(|trigger| fx(trigger.price)),
        start_trigger_direction: view.trigger.map(|trigger| {
            match trigger.direction {
                matchengine_ledger::grid::TRIGGER_ABOVE => "above",
                _ => "below",
            }
            .to_string()
        }),
        range_action: range_action_name(view.risk.range_action),
        working_children: view.working_children,
        filled_qty: fx(view.filled_qty),
        cancelled_qty: fx(view.cancelled_qty),
        dormant_levels: view.dormant_levels.clone(),
        pending_action: view.pending_action.map(|action| GridPendingActionJson {
            kind: match action.kind {
                0 => "replenishment".to_string(),
                1 => "activation".to_string(),
                2 => "close".to_string(),
                _ => "child_missing".to_string(),
            },
            reason: reason_name(action.reason).to_string(),
            revision: action.revision,
            level: action.level,
            side: action.side.map(|side| {
                match side {
                    1 => "buy",
                    _ => "sell",
                }
                .to_string()
            }),
            qty: fx(action.qty),
            price: fx(action.price),
            fill_seq: action.fill_seq,
        }),
        last_decision_id: view.last_decision_id,
        config_fingerprint: format!("{:016x}", view.config_fingerprint),
        funds: view
            .funds
            .iter()
            .map(|funds| GridFundsJson {
                asset: asset_code(
                    funds.asset,
                    info.base_asset_id,
                    &info.base_asset,
                    info.quote_asset_id,
                    &info.quote_asset,
                ),
                available: fx(funds.available),
                held: fx(funds.held),
                reserved: fx(funds.reserved),
                takeable: takeable_funds(funds),
            })
            .collect(),
        created_ts_ms: view.created_ts_ms,
        updated_seq: view.updated_seq,
        terminal_seq: view.terminal_seq,
    }
}

/// Converts a filtered ledger list projection.
pub fn grid_list_json(
    view: &GridListView,
    info: &GridSymbolView,
    target: GridTargetJson,
    seq: u64,
) -> GridListJson {
    GridListJson {
        policy: GridPolicyJson::from(&view.policy),
        target: Some(target),
        grids: view
            .grids
            .iter()
            .map(|grid| grid_json(grid, info))
            .collect(),
        seq,
    }
}

/// Validates and converts a create request's range action.
pub fn create_range_action(name: Option<&str>) -> Result<Option<u8>, String> {
    range_action_by_name(name)
}

/// One ladder level in a strategy detail response.
#[derive(Clone, Debug, Serialize)]
pub struct GridLevelJson {
    pub index: u32,
    pub price: Fixed,
    pub side: Option<String>,
    pub state: String,
    pub dormant: bool,
    pub working_children: u32,
    pub order_count: u32,
    pub last_order_id: Option<String>,
}

/// Strategy detail: the list projection plus the rebuilt ladder.
#[derive(Clone, Debug, Serialize)]
pub struct GridDetailJson {
    #[serde(flatten)]
    pub grid: GridJson,
    pub levels: Vec<GridLevelJson>,
}

/// One managed grid child order.
#[derive(Clone, Debug, Serialize)]
pub struct GridOrderJson {
    pub order_id: String,
    pub strategy_id: u64,
    pub level: u32,
    pub slice: u32,
    pub side: String,
    pub price: Fixed,
    pub volume: Fixed,
    pub filled_volume: Fixed,
    pub open_volume: Fixed,
    pub state: String,
    pub cancel_pending: bool,
    pub submit: String,
    pub cancel: Option<String>,
    pub amend: Option<String>,
    pub engine_id: Option<u64>,
    pub engine_sequence: Option<u64>,
    pub client_order_id: Option<String>,
    pub created_seq: u64,
    pub updated_seq: u64,
    pub managed: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct GridOrderPage {
    pub strategy_id: u64,
    pub orders: Vec<GridOrderJson>,
    pub has_more: bool,
    pub next_before_seq: Option<u64>,
    pub next_before_order_id: Option<String>,
}

/// One strategy fill leg annotated with its grid level and replay PnL.
#[derive(Clone, Debug, Serialize)]
pub struct GridFillJson {
    pub trade_id: String,
    pub order_id: String,
    pub order_sequence: u64,
    pub client_order_id: Option<String>,
    pub level: u32,
    pub slice: u32,
    pub side: String,
    pub maker: bool,
    pub price: Fixed,
    pub volume: Fixed,
    pub notional: Fixed,
    pub fee: Fixed,
    pub fee_asset: String,
    pub realized_pnl: Fixed,
    pub time_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct GridFillPage {
    pub strategy_id: u64,
    pub fills: Vec<GridFillJson>,
    pub has_more: bool,
    pub next_before_trade_id: Option<u64>,
    pub available: bool,
}

/// Strategy PnL summary derived from projected fills and the current mark.
#[derive(Clone, Debug, Serialize)]
pub struct GridPnlJson {
    pub strategy_id: u64,
    pub mark_price: Option<Fixed>,
    pub realized_pnl: Fixed,
    pub unrealized_pnl: Fixed,
    pub total_pnl: Fixed,
    pub gross_pnl: Fixed,
    pub fees_paid: Fixed,
    pub funding_pnl: Fixed,
    pub matched_cycles: u32,
    pub fill_count: u32,
    pub inventory_qty: Fixed,
    pub average_entry_price: Option<Fixed>,
    pub transfer_count: u32,
}

/// One parent↔strategy transfer audit row.
#[derive(Clone, Debug, Serialize)]
pub struct GridTransferJson {
    pub transfer_id: String,
    pub strategy_id: u64,
    pub direction: String,
    pub asset: String,
    pub amount: Fixed,
    pub seq: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct GridTransferPage {
    pub strategy_id: u64,
    pub transfers: Vec<GridTransferJson>,
    pub has_more: bool,
    pub next_before_seq: Option<u64>,
}

fn is_terminal_order_state(state: &str) -> bool {
    matches!(state, "filled" | "cancelled" | "rejected" | "expired")
}

/// Projects managed child orders for one strategy from ledger order views.
pub fn grid_orders_json(views: &[OrderView], strategy_id: u64) -> Vec<GridOrderJson> {
    let mut orders = Vec::new();
    for view in views {
        let Some((owner, level, slice)) =
            matchengine_ledger::grid::grid_child_identity(view.order.id, view.order.hold_id)
        else {
            continue;
        };
        if owner != strategy_id {
            continue;
        }
        let order = &view.order;
        orders.push(GridOrderJson {
            order_id: order.id.to_string(),
            strategy_id,
            level,
            slice,
            side: match order.side {
                OrderSide::Buy => "buy".to_string(),
                OrderSide::Sell => "sell".to_string(),
            },
            price: order.price,
            volume: order.volume,
            filled_volume: order.filled_volume,
            open_volume: order.open_volume(),
            state: order.state.as_str().to_string(),
            cancel_pending: order.cancel_pending,
            submit: view.submit.as_str().to_string(),
            cancel: view.cancel.map(|state| state.as_str().to_string()),
            amend: view.amend.map(|state| state.as_str().to_string()),
            engine_id: order.engine_id,
            engine_sequence: order.engine_sequence,
            client_order_id: view.client_order_id.clone(),
            created_seq: order.created_seq,
            updated_seq: order.updated_seq,
            managed: true,
        });
    }
    orders
}

/// Filters and cursor-pages strategy orders newest-first by `(created_seq, order_id)`.
#[allow(clippy::too_many_arguments)]
pub fn paginate_grid_orders(
    mut orders: Vec<GridOrderJson>,
    strategy_id: u64,
    level: Option<u32>,
    side: Option<&str>,
    state: Option<&str>,
    before_seq: Option<u64>,
    before_order_id: Option<u128>,
    limit: usize,
) -> GridOrderPage {
    let side = side.map(|value| value.trim().to_ascii_lowercase());
    let state = state.map(|value| value.trim().to_ascii_lowercase());
    orders.retain(|order| {
        if level.is_some_and(|wanted| order.level != wanted) {
            return false;
        }
        if side
            .as_deref()
            .is_some_and(|wanted| !wanted.is_empty() && order.side != wanted)
        {
            return false;
        }
        match state.as_deref() {
            None | Some("") | Some("all") => {}
            Some("working") => {
                if is_terminal_order_state(&order.state) {
                    return false;
                }
            }
            Some("terminal") => {
                if !is_terminal_order_state(&order.state) {
                    return false;
                }
            }
            Some(wanted) => {
                if order.state != wanted {
                    return false;
                }
            }
        }
        true
    });
    orders.sort_unstable_by(|left, right| {
        let left_id = left.order_id.parse::<u128>().unwrap_or(0);
        let right_id = right.order_id.parse::<u128>().unwrap_or(0);
        right
            .created_seq
            .cmp(&left.created_seq)
            .then_with(|| right_id.cmp(&left_id))
    });
    if let Some(before_seq) = before_seq {
        let before_id = before_order_id.unwrap_or(u128::MAX);
        orders.retain(|order| {
            let order_id = order.order_id.parse::<u128>().unwrap_or(0);
            order.created_seq < before_seq
                || (order.created_seq == before_seq && order_id < before_id)
        });
    }
    let limit = limit.clamp(1, 2000);
    let has_more = orders.len() > limit;
    orders.truncate(limit);
    let next_before_seq = has_more
        .then(|| orders.last().map(|order| order.created_seq))
        .flatten();
    let next_before_order_id = has_more
        .then(|| orders.last().map(|order| order.order_id.clone()))
        .flatten();
    GridOrderPage {
        strategy_id,
        orders,
        has_more,
        next_before_seq,
        next_before_order_id,
    }
}

/// Rebuilds the ladder with working/dormant state for a strategy.
pub fn grid_levels_json(grid: &GridView, orders: &[GridOrderJson]) -> Vec<GridLevelJson> {
    let layout = matchengine_ledger::grid::grid_level_layout(&grid.params, grid.reference)
        .unwrap_or_default();
    layout
        .into_iter()
        .map(|level| {
            let dormant = grid.dormant_levels.contains(&level.index);
            let level_orders: Vec<&GridOrderJson> = orders
                .iter()
                .filter(|order| order.level == level.index)
                .collect();
            let working_children = level_orders
                .iter()
                .filter(|order| !is_terminal_order_state(&order.state))
                .count() as u32;
            let state = if dormant {
                "dormant"
            } else if working_children > 0 {
                "working"
            } else {
                "idle"
            };
            let last_order_id = level_orders
                .iter()
                .max_by_key(|order| (order.updated_seq, order.order_id.clone()))
                .map(|order| order.order_id.clone());
            GridLevelJson {
                index: level.index,
                price: Fixed::from_raw(level.price),
                side: level.side.map(|side| {
                    if side == 0 {
                        "buy".to_string()
                    } else {
                        "sell".to_string()
                    }
                }),
                state: state.to_string(),
                dormant,
                working_children,
                order_count: level_orders.len() as u32,
                last_order_id,
            }
        })
        .collect()
}

/// Initial spot inventory at activation, matching the ledger's `filled_qty`.
pub fn grid_initial_base_inventory(grid: &GridView) -> Fixed {
    if grid.params.product != 0 {
        return Fixed::from_raw(grid.params.initial_position);
    }
    let Some(reference) = grid.reference else {
        return Fixed::from_raw(grid.params.initial_position);
    };
    let sell_levels = matchengine_ledger::grid::grid_level_layout(&grid.params, Some(reference))
        .unwrap_or_default()
        .into_iter()
        .filter(|level| level.side == Some(1))
        .count() as i128;
    Fixed::from_raw(
        grid.params
            .initial_position
            .saturating_add(grid.params.quantity_per_grid.saturating_mul(sell_levels)),
    )
}

/// Chronological ordering matching ledger replay.
pub fn sort_grid_fills_chronological(fills: &mut [ProjectedFillRow]) {
    fills.sort_by_key(|fill| {
        (
            fill.time_ms,
            fill.trade_id,
            fill.order_sequence,
            fill.order_id,
        )
    });
}

/// Fills belonging to one grid strategy's deterministic child orders.
pub fn filter_grid_fills(rows: &[ProjectedFillRow], strategy_id: u64) -> Vec<ProjectedFillRow> {
    rows.iter()
        .filter(|fill| {
            matchengine_ledger::grid::decode_grid_order_id(fill.order_id)
                .is_some_and(|(owner, _, _)| owner == strategy_id)
        })
        .cloned()
        .collect()
}

struct GridFillReplay {
    pnls: Vec<Fixed>,
    realized: Fixed,
    fees_paid: Fixed,
    inventory: Fixed,
    average_entry: Option<Fixed>,
    matched_cycles: u32,
}

fn replay_grid_fills(
    fills: &[ProjectedFillRow],
    initial_base: Fixed,
    initial_cost: Option<Fixed>,
    quote_asset: u32,
    base_asset: u32,
) -> GridFillReplay {
    let mut inventory = initial_base;
    let mut average_entry = (initial_base > Fixed::ZERO)
        .then_some(initial_cost)
        .flatten();
    let mut realized = Fixed::ZERO;
    let mut fees_paid = Fixed::ZERO;
    let mut matched_cycles = 0u32;
    let mut pnls = Vec::with_capacity(fills.len());
    for fill in fills {
        let base_fee = if fill.fee_asset == base_asset {
            fill.fee
        } else {
            Fixed::ZERO
        };
        let quote_fee = if fill.fee_asset == quote_asset {
            fill.fee
        } else {
            Fixed::ZERO
        };
        let base_fee_quote = fill.price.checked_mul(base_fee).unwrap_or(Fixed::ZERO);
        fees_paid = fees_paid
            .saturating_add(quote_fee)
            .saturating_add(base_fee_quote);
        let fill_pnl = if fill.side_buy {
            let acquired = fill.volume.checked_sub(base_fee).unwrap_or(Fixed::ZERO);
            let cost = fill.notional.saturating_add(quote_fee);
            let previous_basis = average_entry
                .and_then(|cost| cost.checked_mul(inventory))
                .unwrap_or(Fixed::ZERO);
            let next_inventory = inventory.saturating_add(acquired);
            if next_inventory > Fixed::ZERO {
                average_entry = cost
                    .saturating_add(previous_basis)
                    .checked_div(next_inventory);
            }
            inventory = next_inventory;
            Fixed::ZERO
        } else {
            let disposed = fill.volume.saturating_add(base_fee);
            let proceeds = fill.notional.checked_sub(quote_fee).unwrap_or(Fixed::ZERO);
            let basis = average_entry
                .and_then(|cost| cost.checked_mul(disposed))
                .unwrap_or(Fixed::ZERO);
            let pnl = proceeds.checked_sub(basis).unwrap_or(Fixed::ZERO);
            realized = realized.saturating_add(pnl);
            inventory = inventory.checked_sub(disposed).unwrap_or(Fixed::ZERO);
            if inventory <= Fixed::ZERO {
                inventory = Fixed::ZERO;
                average_entry = None;
            }
            matched_cycles = matched_cycles.saturating_add(1);
            pnl
        };
        pnls.push(fill_pnl);
    }
    GridFillReplay {
        pnls,
        realized,
        fees_paid,
        inventory,
        average_entry,
        matched_cycles,
    }
}

/// Projects strategy fill rows, attaching replay PnL and grid level metadata.
pub fn grid_fills_json(
    fills: &[ProjectedFillRow],
    grid: &GridView,
    info: &GridSymbolView,
) -> Vec<GridFillJson> {
    let initial_base = grid_initial_base_inventory(grid);
    let initial_cost = grid.reference.map(Fixed::from_raw);
    let replay = replay_grid_fills(
        fills,
        initial_base,
        initial_cost,
        grid.params.quote_asset,
        grid.params.base_asset,
    );
    fills
        .iter()
        .zip(replay.pnls.iter().copied())
        .filter_map(|(fill, realized_pnl)| {
            let (_, level, slice) = matchengine_ledger::grid::decode_grid_order_id(fill.order_id)?;
            Some(GridFillJson {
                trade_id: fill.trade_id.to_string(),
                order_id: fill.order_id.to_string(),
                order_sequence: fill.order_sequence,
                client_order_id: fill.client_order_id.clone(),
                level,
                slice,
                side: if fill.side_buy {
                    "buy".to_string()
                } else {
                    "sell".to_string()
                },
                maker: fill.is_maker,
                price: fill.price,
                volume: fill.volume,
                notional: fill.notional,
                fee: fill.fee,
                fee_asset: asset_code(
                    fill.fee_asset,
                    info.base_asset_id,
                    &info.base_asset,
                    info.quote_asset_id,
                    &info.quote_asset,
                ),
                realized_pnl,
                time_ms: fill.time_ms,
            })
        })
        .collect()
}

pub fn grid_pnl_json(
    grid: &GridView,
    info: &GridSymbolView,
    fills_chronological: &[ProjectedFillRow],
    mark_price: Option<Fixed>,
    transfer_count: u32,
) -> GridPnlJson {
    let initial_base = grid_initial_base_inventory(grid);
    let initial_cost = grid.reference.map(Fixed::from_raw);
    let replay = replay_grid_fills(
        fills_chronological,
        initial_base,
        initial_cost,
        grid.params.quote_asset,
        grid.params.base_asset,
    );
    let unrealized = match (mark_price, replay.average_entry) {
        (Some(mark), Some(entry)) if replay.inventory > Fixed::ZERO => {
            let _ = info;
            mark.checked_sub(entry)
                .and_then(|diff| diff.checked_mul(replay.inventory))
                .unwrap_or(Fixed::ZERO)
        }
        _ => Fixed::ZERO,
    };
    let total = replay.realized.saturating_add(unrealized);
    GridPnlJson {
        strategy_id: grid.strategy_id,
        mark_price,
        realized_pnl: replay.realized,
        unrealized_pnl: unrealized,
        total_pnl: total,
        gross_pnl: total.saturating_add(replay.fees_paid),
        fees_paid: replay.fees_paid,
        funding_pnl: Fixed::ZERO,
        matched_cycles: replay.matched_cycles,
        fill_count: fills_chronological.len() as u32,
        inventory_qty: replay.inventory,
        average_entry_price: replay.average_entry,
        transfer_count,
    }
}

/// Maps ledger transfer audit rows into API rows for one strategy.
pub fn grid_transfers_json(
    rows: &[GridTransferRecord],
    info: &GridSymbolView,
) -> Vec<GridTransferJson> {
    rows.iter()
        .map(|row| GridTransferJson {
            transfer_id: format!("{:016x}", row.client_transfer_id_hash),
            strategy_id: row.strategy_id,
            direction: if row.direction == matchengine_ledger::grid::TRANSFER_ADD {
                "add".to_string()
            } else {
                "take".to_string()
            },
            asset: asset_code(
                row.asset,
                info.base_asset_id,
                &info.base_asset,
                info.quote_asset_id,
                &info.quote_asset,
            ),
            amount: Fixed::from_raw(row.amount),
            seq: row.seq,
        })
        .collect()
}

/// Cursor-pages transfers newest-first by ledger sequence.
pub fn paginate_grid_transfers(
    mut transfers: Vec<GridTransferJson>,
    strategy_id: u64,
    before_seq: Option<u64>,
    limit: usize,
) -> GridTransferPage {
    if let Some(before_seq) = before_seq {
        transfers.retain(|row| row.seq < before_seq);
    }
    transfers.sort_unstable_by_key(|row| std::cmp::Reverse(row.seq));
    let limit = limit.clamp(1, 1000);
    let has_more = transfers.len() > limit;
    transfers.truncate(limit);
    let next_before_seq = has_more
        .then(|| transfers.last().map(|row| row.seq))
        .flatten();
    GridTransferPage {
        strategy_id,
        transfers,
        has_more,
        next_before_seq,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_resolution_matches_target_codes_and_ids() {
        assert_eq!(resolve_grid_asset("GBP", "GBP", 7, "USD", 9), Ok(7));
        assert_eq!(resolve_grid_asset("usd", "GBP", 7, "USD", 9), Ok(9));
        assert_eq!(resolve_grid_asset("9", "GBP", 7, "USD", 9), Ok(9));
        assert!(resolve_grid_asset("EUR", "GBP", 7, "USD", 9).is_err());
        assert_eq!(asset_code(7, 7, "GBP", 9, "USD"), "GBP");
        assert_eq!(asset_code(9, 7, "GBP", 9, "USD"), "USD");
        assert_eq!(asset_code(42, 7, "GBP", 9, "USD"), "asset:42");
    }

    #[test]
    fn status_fence_reason_labels_cover_mvp_states() {
        for (code, label) in [
            (0, "armed"),
            (1, "active"),
            (2, "paused"),
            (3, "stopping"),
            (4, "stopped"),
            (5, "completed"),
            (8, "failed"),
            (99, "unknown"),
        ] {
            assert_eq!(status_name(code), label);
        }
        assert_eq!(fence_name(0), "none");
        assert_eq!(fence_name(3), "close");
        assert_eq!(reason_name(6), "take_profit");
        assert_eq!(reason_name(99), "unknown");
        assert_eq!(product_name(0), "spot");
        assert_eq!(product_name(2), "delivery");
        assert_eq!(mode_name(0), "long");
        assert_eq!(spacing_name(0), "arithmetic");
        assert_eq!(range_action_name(Some(1)), Some("close".to_string()));
    }

    #[test]
    fn range_action_rejects_unknown_values() {
        assert_eq!(create_range_action(None), Ok(Some(0)));
        assert_eq!(create_range_action(Some("close")), Ok(Some(1)));
        assert!(create_range_action(Some("trail")).is_err());
    }

    #[test]
    fn risk_update_body_distinguishes_omitted_fields_from_explicit_nulls() {
        let request: GridRiskUpdateRequest = serde_json::from_str(
            r#"{
                "target":"gbpusd",
                "user_id":7,
                "expected_revision":3,
                "take_profit_price":null,
                "range_action":"close"
            }"#,
        )
        .unwrap();
        assert_eq!(request.take_profit_price, Some(None));
        assert_eq!(request.stop_loss_price, None);
        assert_eq!(request.range_action, Some(Some("close".to_string())));

        let request: GridRiskUpdateRequest = serde_json::from_str(
            r#"{
                "target":"gbpusd",
                "user_id":7,
                "expected_revision":4,
                "stop_loss_price":"1.29750"
            }"#,
        )
        .unwrap();
        assert_eq!(request.take_profit_price, None);
        assert_eq!(
            request.stop_loss_price,
            Some(Some("1.29750".parse::<Fixed>().unwrap()))
        );
        assert_eq!(request.range_action, None);
    }

    #[test]
    fn admission_policy_request_defaults_and_json_mirror_match() {
        let request: GridPolicyRequest =
            serde_json::from_str(r#"{"enabled":true,"target":"gbpusd"}"#).unwrap();
        assert!(request.enabled);
        assert_eq!(request.max_grids_per_user, 10);
        assert_eq!(request.max_children_per_grid, 200);
        assert_eq!(request.max_active_grids, 10_000);
        assert_eq!(request.max_grids_per_symbol, 200);
        assert_eq!(request.max_same_fingerprint, 32);
        assert_eq!(request.max_trigger_bucket, 64);
        assert_eq!(request.max_tp_sl_bucket, 64);
        assert_eq!(request.price_bucket_ticks, 100);
        assert_eq!(request.max_grid_children_per_user, 2_000);
        assert_eq!(request.max_grid_children_per_symbol, 1_000);
        assert_eq!(request.reserved_risk_slots, 8);
        assert!(request.entries_enabled);
        let policy = GridPolicy::default();
        let json = GridPolicyJson::from(&policy);
        assert_eq!(json.max_grids_per_symbol, policy.max_grids_per_symbol);
        assert_eq!(json.max_same_fingerprint, policy.max_same_fingerprint);
        assert_eq!(json.max_trigger_bucket, policy.max_trigger_bucket);
        assert_eq!(json.max_tp_sl_bucket, policy.max_tp_sl_bucket);
        assert_eq!(json.price_bucket_ticks, policy.price_bucket_ticks);
        assert_eq!(
            json.max_grid_children_per_user,
            policy.max_grid_children_per_user
        );
        assert_eq!(
            json.max_grid_children_per_symbol,
            policy.max_grid_children_per_symbol
        );
        assert_eq!(json.reserved_risk_slots, policy.reserved_risk_slots);
        assert_eq!(json.entries_enabled, policy.entries_enabled);
    }

    #[test]
    fn takeable_funds_clamps_at_zero() {
        let positive = GridAssetFunds {
            asset: 20,
            available: 100,
            held: 20,
            reserved: 20,
            takeable: 80,
        };
        assert_eq!(takeable_funds(&positive), Fixed::from_raw(80));
        let over = GridAssetFunds {
            takeable: -5,
            ..positive
        };
        assert_eq!(takeable_funds(&over), Fixed::ZERO);
    }
    fn sample_info() -> GridSymbolView {
        GridSymbolView {
            target: "gbpusd".to_string(),
            symbol: "GBPUSD".to_string(),
            display_symbol: "GBP/USD".to_string(),
            base_asset: "GBP".to_string(),
            quote_asset: "USD".to_string(),
            base_asset_id: 1,
            quote_asset_id: 2,
        }
    }

    fn sample_grid() -> GridView {
        use matchengine_ledger::grid::GridAssetFunds;
        use matchengine_ledger::grid::GridParams;
        use matchengine_ledger::grid::GridRisk;
        let scale = 1_000_000_000_000_000_000i128;
        GridView {
            strategy_id: 1,
            owner_user_id: 7,
            target: 1,
            client_strategy_id: "g1".to_string(),
            semantics_version: 1,
            status: matchengine_ledger::grid::STATUS_ACTIVE,
            fence_target: 0,
            stop_reason: None,
            revision: 1,
            params: GridParams {
                product: 0,
                mode: 0,
                lower_price: scale * 1_298 / 1_000,
                upper_price: scale * 1_302 / 1_000,
                grid_count: 8,
                spacing: 0,
                quantity_per_grid: 7_690_000_000_000_000_000,
                leverage: 1,
                initial_position: 0,
                base_asset: 1,
                quote_asset: 2,
                margin_asset: 2,
                price_tick: scale / 100_000,
                qty_step: scale / 100,
                transfer_step: scale / 100,
                min_qty: scale / 100,
                max_grid_count: 200,
                allow_short: false,
                allow_cross_zero: false,
                max_leverage: 1,
                fee_buffer_bps: 2,
                initial_margin_rate_bps: 0,
                min_health_buffer: 0,
            },
            risk: GridRisk::default(),
            trigger: None,
            reference: Some(scale * 1_300 / 1_000),
            decision_watermark: 0,
            last_fill_seq: 0,
            working_children: 0,
            next_slice: 9,
            filled_qty: 30_760_000_000_000_000_000,
            cancelled_qty: 0,
            dormant_levels: vec![0],
            pending_action: None,
            last_decision_id: None,
            config_fingerprint: 1,
            created_ts_ms: 1,
            updated_seq: 1,
            terminal_seq: None,
            funds: vec![GridAssetFunds {
                asset: 1,
                available: 0,
                held: 0,
                reserved: 0,
                takeable: 0,
            }],
        }
    }

    fn sample_fill(
        log_index: u64,
        order_id: u128,
        side_buy: bool,
        price: i128,
        volume: i128,
        fee: i128,
        fee_asset: u32,
    ) -> ProjectedFillRow {
        let scale = 1_000_000_000_000_000_000i128;
        let order_sequence = 10 + log_index;
        ProjectedFillRow {
            order_id,
            order_sequence,
            client_order_id: None,
            side_buy,
            is_maker: false,
            price: Fixed::from_raw(price * scale / 1_000),
            volume: Fixed::from_raw(volume * scale / 1_000),
            notional: Fixed::from_raw(price * volume * scale / 1_000_000),
            fee: Fixed::from_raw(fee * scale / 1_000),
            fee_asset,
            time_ms: 1_000 + log_index,
            trade_id: log_index * 1_000,
            realized_pnl: Fixed::ZERO,
        }
    }

    #[test]
    fn grid_orders_levels_and_transfers_are_projected_from_ledger_views() {
        use matchengine_ledger::types::OrderIntent;
        use matchengine_ledger::types::OrderState;
        use matchengine_ledger::types::OrderView;
        use matchengine_ledger::types::OutboxState;
        use matchengine_raft::order_book::Order;
        let id = matchengine_ledger::grid::grid_order_id(1, 4, 9);
        let hold = matchengine_ledger::grid::grid_hold_id(1, 4, 9);
        let engine_order = Order::new(
            matchengine_raft::order_book::OrderSide::Sell,
            Fixed::from_units(101),
            Fixed::from_units(2),
            0,
        );
        let intent = OrderIntent {
            id,
            client_key: id,
            user: 7,
            target: 1,
            side: OrderSide::Sell,
            base_asset: 1,
            quote_asset: 2,
            price: Fixed::from_units(101),
            volume: Fixed::from_units(2),
            filled_volume: Fixed::from_units(1),
            placement_price: Fixed::from_units(101),
            placement_volume: Fixed::from_units(2),
            placement_hold_amount: Fixed::from_units(2),
            hold_id: hold,
            hold_asset: 1,
            hold_amount: Fixed::from_units(1),
            state: OrderState::PartiallyFilled,
            cancel_pending: false,
            engine_id: Some(1),
            engine_sequence: Some(12),
            pending_amend: None,
            engine_order,
            created_seq: 9,
            updated_seq: 10,
        };
        let view = OrderView {
            order: intent,
            submit: OutboxState::Done,
            cancel: None,
            amend: None,
            client_order_id: None,
        };
        // A manual order whose id does not match the deterministic hold pair is ignored.
        let mut manual = view.clone();
        manual.order.id = 77;
        manual.order.hold_id = 77;
        let orders = grid_orders_json(&[view, manual], 1);
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].level, 4);
        assert_eq!(orders[0].slice, 9);
        assert_eq!(orders[0].side, "sell");
        assert_eq!(orders[0].open_volume, Fixed::from_units(1));
        assert!(orders[0].managed);
        let page = paginate_grid_orders(
            orders.clone(),
            1,
            Some(4),
            Some("sell"),
            Some("working"),
            None,
            None,
            10,
        );
        assert_eq!(page.orders.len(), 1);
        let page = paginate_grid_orders(orders, 1, None, None, Some("filled"), None, None, 10);
        assert!(page.orders.is_empty());
        let grid = sample_grid();
        let levels = grid_levels_json(&grid, &[]);
        assert_eq!(levels.len(), 8);
        assert_eq!(levels[0].state, "dormant");
        assert!(levels[0].dormant);
        assert!(levels[3].side.is_some());
        let transfers = paginate_grid_transfers(
            grid_transfers_json(
                &[
                    GridTransferRecord {
                        strategy_id: 1,
                        owner_user_id: 7,
                        direction: matchengine_ledger::grid::TRANSFER_ADD,
                        asset: 2,
                        amount: 10_000_000_000_000_000_000,
                        client_transfer_id_hash: 0xab,
                        seq: 2,
                    },
                    GridTransferRecord {
                        strategy_id: 1,
                        owner_user_id: 7,
                        direction: matchengine_ledger::grid::TRANSFER_TAKE,
                        asset: 1,
                        amount: 20_000_000_000_000_000_000,
                        client_transfer_id_hash: 0xcd,
                        seq: 3,
                    },
                ],
                &sample_info(),
            ),
            1,
            None,
            10,
        );
        assert_eq!(transfers.transfers.len(), 2);
        assert_eq!(transfers.transfers[0].seq, 3);
        assert_eq!(transfers.transfers[0].direction, "take");
        assert_eq!(transfers.transfers[0].transfer_id, "00000000000000cd");
        assert_eq!(transfers.transfers[1].asset, "USD");
    }

    #[test]
    fn grid_pnl_replays_buy_sell_fees_and_mark() {
        let grid = sample_grid();
        let info = sample_info();
        let scale = 1_000_000_000_000_000_000i128;
        let initial = grid_initial_base_inventory(&grid);
        assert_eq!(initial, Fixed::from_raw(4 * grid.params.quantity_per_grid));
        // Buy 1 @ 1.000 (fee 0.001 quote), then sell 1 @ 1.100 (fee 0 quote).
        let buy_id = matchengine_ledger::grid::grid_order_id(1, 3, 9);
        let sell_id = matchengine_ledger::grid::grid_order_id(1, 4, 9);
        let mut fills = vec![
            sample_fill(1, buy_id, true, 1_000, 1_000, 1, 2),
            sample_fill(2, sell_id, false, 1_100, 1_000, 0, 2),
        ];
        sort_grid_fills_chronological(&mut fills);
        let filtered = filter_grid_fills(&fills, 1);
        assert_eq!(filtered.len(), 2);
        let mark = Fixed::from_raw(scale * 1_150 / 1_000);
        let pnl = grid_pnl_json(&grid, &info, &filtered, Some(mark), 2);
        assert_eq!(pnl.fill_count, 2);
        assert_eq!(pnl.matched_cycles, 1);
        assert_eq!(pnl.transfer_count, 2);
        assert_eq!(pnl.mark_price, Some(mark));
        // Initial cost basis 1.300 * 4 grids; buy adds cost 1.001 for net 0.999 base.
        // Sell 1 at 1.100 versus average cost around 1.300 -> realized loss.
        assert!(pnl.realized_pnl < Fixed::ZERO);
        assert!(pnl.unrealized_pnl < Fixed::ZERO);
        assert_eq!(
            pnl.total_pnl,
            pnl.realized_pnl.saturating_add(pnl.unrealized_pnl)
        );
        assert_eq!(pnl.gross_pnl, pnl.total_pnl.saturating_add(pnl.fees_paid));
        let json_fills = grid_fills_json(&filtered, &grid, &info);
        assert_eq!(json_fills.len(), 2);
        assert_eq!(json_fills[0].fee_asset, "USD");
        assert_eq!(json_fills[1].level, 4);
        assert_eq!(json_fills[1].realized_pnl, pnl.realized_pnl);
        // Filter rejects fills from other strategy ids.
        assert!(filter_grid_fills(&filtered, 2).is_empty());
    }

    #[test]
    fn grid_order_id_bounds_match_every_encoded_child_and_reject_wide_ids() {
        for strategy in [0u64, 1, 42, (1u64 << 40) - 1] {
            let (lower, upper) = grid_order_id_bounds(strategy).unwrap();
            for (level, slice) in [(0u32, 0u32), (1, 2), (199, u32::MAX)] {
                let id = matchengine_ledger::grid::grid_order_id(strategy, level, slice);
                assert!(id >= lower && id < upper);
                assert_eq!(
                    matchengine_ledger::grid::decode_grid_order_id(id).map(|child| child.0),
                    Some(strategy)
                );
            }
            // The next strategy's first child is exactly at the upper bound.
            if strategy < (1u64 << 40) - 1 {
                let next = matchengine_ledger::grid::grid_order_id(strategy + 1, 0, 0);
                assert_eq!(next, upper);
            }
        }
        assert!(grid_order_id_bounds(1u64 << 40).is_none());
        assert!(grid_order_id_bounds(u64::MAX).is_none());
    }
}
