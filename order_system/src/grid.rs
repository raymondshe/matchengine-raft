//! Grid trading JSON projections for the spot grid MVP.
//!
//! Grids run on existing spot targets (for example GBP/USD and SPYI/USD). The
//! target's replicated symbol config supplies base/quote asset ids, price tick
//! and lot step; nothing about the pair is hardcoded here.

use matchengine_ledger::grid::GridAssetFunds;
use matchengine_ledger::grid::GridListView;
use matchengine_ledger::grid::GridPolicy;
use matchengine_ledger::grid::GridView;
use matchengine_raft::order_book::Fixed;
use serde::Deserialize;
use serde::Serialize;

/// One grid strategy as returned by `GET /api/v1/grids` and create/action routes.
#[derive(Clone, Debug, Serialize)]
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
    pub range_action: Option<String>,
    pub working_children: u32,
    pub funds: Vec<GridFundsJson>,
    pub created_ts_ms: u64,
    pub updated_seq: u64,
    pub terminal_seq: Option<u64>,
}

/// Per-asset strategy funds.
#[derive(Clone, Debug, Serialize)]
pub struct GridFundsJson {
    pub asset: String,
    pub available: Fixed,
    pub held: Fixed,
    pub reserved: Fixed,
    pub takeable: Fixed,
}

/// Symbol/rule metadata and suggested create-form defaults for one spot target.
#[derive(Clone, Debug, Serialize)]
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
#[derive(Clone, Debug, Serialize)]
pub struct GridListJson {
    pub policy: GridPolicyJson,
    pub target: Option<GridTargetJson>,
    pub grids: Vec<GridJson>,
    pub seq: u64,
}

/// Replicated operator policy.
#[derive(Clone, Debug, Serialize)]
pub struct GridPolicyJson {
    pub enabled: bool,
    pub max_grids_per_user: u32,
    pub max_children_per_grid: u32,
    pub max_active_grids: u32,
}

impl From<&GridPolicy> for GridPolicyJson {
    fn from(policy: &GridPolicy) -> Self {
        Self {
            enabled: policy.enabled,
            max_grids_per_user: policy.max_grids_per_user,
            max_children_per_grid: policy.max_children_per_grid,
            max_active_grids: policy.max_active_grids,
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
    pub reference_price: Fixed,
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
        range_action: range_action_name(view.risk.range_action),
        working_children: view.working_children,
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
}
