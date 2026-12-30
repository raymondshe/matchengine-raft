//! Grid trading BFF orchestration for the spot grid MVP.
//!
//! Grids run on existing spot targets (for example `gbpusd` and `spyiusd`).
//! The target's replicated symbol config provides asset ids, price tick and
//! lot step; child orders carry the target's engine symbol id and ledger
//! target. The ledger owns grid state, balances, holds and outbox records.

use super::*;
use crate::grid::GridActionRequest;
use crate::grid::GridCreateRequest;
use crate::grid::GridJson;
use crate::grid::GridListJson;
use crate::grid::GridPolicyJson;
use crate::grid::GridPolicyRequest;
use crate::grid::GridSymbolView;
use crate::grid::GridTargetJson;
use crate::grid::GridTransferRequest;
use crate::grid::create_range_action;
use crate::grid::grid_json;
use crate::grid::grid_list_json;
use crate::grid::resolve_grid_asset;
use actix_web::http::StatusCode;
use matchengine_ledger::grid::GridParams as LedgerGridParams;
use matchengine_ledger::grid::GridRisk as LedgerGridRisk;
use matchengine_ledger::types::LedgerOutcome;
use matchengine_ledger::types::asset_id;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

/// 18-decimal fixed scale for transfer-step arithmetic.
const SCALE: i128 = 1_000_000_000_000_000_000;
/// Currency precision for parent↔strategy live transfers (0.01).
const TRANSFER_STEP_RAW: i128 = SCALE / 100;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// Number of decimal places represented by an exact step such as `0.01`.
fn step_decimals(step: Fixed) -> u8 {
    let raw = step.raw();
    if raw <= 0 {
        return 0;
    }
    let mut ratio = (SCALE / raw) as u128;
    let mut decimals = 0u8;
    while ratio >= 10 && ratio.is_multiple_of(10) && decimals < 18 {
        ratio /= 10;
        decimals += 1;
    }
    decimals
}

/// Resolved symbol metadata for one spot target.
struct GridSymbolInfo {
    view: GridSymbolView,
    symbol_id: u32,
    price_tick: Fixed,
    base_lot: Fixed,
    price_decimals: u8,
    phase: String,
}

async fn grid_symbol_info(backend: &EngineBackend) -> Result<GridSymbolInfo, ApiError> {
    let config = backend.symbol_config_cached().await?;
    let base_code = config.base_asset.code.clone();
    let quote_code = config.quote_asset.code.clone();
    let base_id = asset_id(&base_code);
    let quote_id = asset_id(&quote_code);
    Ok(GridSymbolInfo {
        view: GridSymbolView {
            target: backend.id.clone(),
            symbol: format!("{base_code}{quote_code}"),
            display_symbol: format!("{base_code}/{quote_code}"),
            base_asset: base_code,
            quote_asset: quote_code,
            base_asset_id: base_id,
            quote_asset_id: quote_id,
        },
        symbol_id: config.symbol_id,
        price_tick: config.price_tick,
        base_lot: config.base_lot,
        price_decimals: config.price_decimals,
        phase: backend.effective_phase(),
    })
}

struct GridSuggestions {
    lower: Option<Fixed>,
    upper: Option<Fixed>,
    reference: Option<Fixed>,
    quantity: Option<Fixed>,
}

/// Builds create-form defaults from the live best bid/ask so they stay close
/// to the current market. Returns `None` fields when the book is empty.
async fn grid_suggestions(backend: &EngineBackend, info: &GridSymbolInfo) -> GridSuggestions {
    let none = GridSuggestions {
        lower: None,
        upper: None,
        reference: None,
        quantity: None,
    };
    let Ok((orders, _stops)) = backend.full_book().await else {
        return none;
    };
    let mut best_bid: Option<Fixed> = None;
    let mut best_ask: Option<Fixed> = None;
    for order in orders.iter() {
        match order.side {
            OrderSide::Buy => {
                if best_bid.is_none_or(|price| order.price > price) {
                    best_bid = Some(order.price);
                }
            }
            OrderSide::Sell => {
                if best_ask.is_none_or(|price| order.price < price) {
                    best_ask = Some(order.price);
                }
            }
        }
    }
    let mid = match (best_bid, best_ask) {
        (Some(bid), Some(ask)) => Some(Fixed::from_raw((bid.raw() + ask.raw()) / 2)),
        (Some(bid), None) => Some(bid),
        (None, Some(ask)) => Some(ask),
        (None, None) => None,
    };
    let Some(mid) = mid else {
        return none;
    };
    let tick_raw = info.price_tick.raw();
    if tick_raw <= 0 || mid.raw() <= 0 {
        return none;
    }
    let floor_tick = |value: i128| (value / tick_raw) * tick_raw;
    let ceil_tick = |value: i128| ((value + tick_raw - 1) / tick_raw) * tick_raw;
    let nearest_tick = |value: i128| ((value + tick_raw / 2) / tick_raw) * tick_raw;
    // ±30 bps band around the mid, widened to at least 9 ticks for 8 levels.
    let width = (mid.raw() / 10_000 * 30).max(tick_raw * 4);
    let lower = floor_tick(mid.raw() - width).max(tick_raw);
    let mut upper = ceil_tick(mid.raw() + width);
    if upper - lower < tick_raw * 9 {
        upper = lower + tick_raw * 9;
    }
    if upper <= lower {
        return none;
    }
    let reference = nearest_tick(mid.raw()).clamp(lower + tick_raw, upper - tick_raw);
    // Suggest a small ~10 quote-unit order, aligned to the lot step.
    let step = info.base_lot.raw().max(1);
    let notional = Fixed::from_units(10).raw();
    let qty_raw = (notional.saturating_mul(SCALE) / mid.raw()).max(step);
    let quantity = ((qty_raw / step).max(1)) * step;
    GridSuggestions {
        lower: Some(Fixed::from_raw(lower)),
        upper: Some(Fixed::from_raw(upper)),
        reference: Some(Fixed::from_raw(reference)),
        quantity: Some(Fixed::from_raw(quantity)),
    }
}

impl EngineBackend {
    /// The spot ledger handle used by spot grid commands.
    fn grid_ledger(&self) -> Result<&LedgerEnforcement, ApiError> {
        if self.product != Product::Spot {
            return Err(ApiError::bad_request("grid MVP supports only spot targets"));
        }
        self.ledger
            .as_ref()
            .ok_or_else(|| ApiError::not_configured("target has no spot ledger"))
    }
}

impl DemoApp {
    async fn grid_find(
        &self,
        info: &GridSymbolInfo,
        ledger: &LedgerEnforcement,
        user_id: u64,
        strategy_id: u64,
    ) -> Result<GridJson, ApiError> {
        let (view, _) = ledger.grid_list(user_id).await?;
        view.grids
            .iter()
            .find(|grid| grid.strategy_id == strategy_id)
            .map(|grid| grid_json(grid, &info.view))
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "grid_not_found",
                    format!("grid strategy {strategy_id} was not found for user {user_id}"),
                )
            })
    }

    /// Lists the user's grids for one spot target plus the replicated policy
    /// and target symbol metadata.
    pub async fn grid_list(&self, target: &str, user_id: u64) -> Result<GridListJson, ApiError> {
        let backend = self.backend(target)?;
        let ledger = backend.grid_ledger()?;
        let info = grid_symbol_info(&backend).await?;
        let (mut view, seq) = ledger.grid_list(user_id).await?;
        // Show only spot grids created for this target's base/quote assets.
        view.grids.retain(|grid| {
            grid.params.product == 0
                && grid.params.base_asset == info.view.base_asset_id
                && grid.params.quote_asset == info.view.quote_asset_id
        });
        let suggestions = grid_suggestions(&backend, &info).await;
        let target_json = GridTargetJson {
            target: info.view.target.clone(),
            symbol: info.view.symbol.clone(),
            display_symbol: info.view.display_symbol.clone(),
            base_asset: info.view.base_asset.clone(),
            quote_asset: info.view.quote_asset.clone(),
            base_asset_id: info.view.base_asset_id,
            quote_asset_id: info.view.quote_asset_id,
            price_tick: info.price_tick,
            price_decimals: info.price_decimals,
            quantity_step: info.base_lot,
            quantity_decimals: step_decimals(info.base_lot),
            phase: info.phase.clone(),
            suggested_lower: suggestions.lower,
            suggested_upper: suggestions.upper,
            suggested_reference: suggestions.reference,
            suggested_quantity: suggestions.quantity,
        };
        Ok(grid_list_json(&view, &info.view, target_json, seq))
    }

    /// Creates and (with a reference price) activates a spot grid on the
    /// selected target using its replicated symbol rules.
    pub async fn grid_create(&self, request: GridCreateRequest) -> Result<GridJson, ApiError> {
        let backend = self.backend(&request.target)?;
        let ledger = backend.grid_ledger()?;
        let info = grid_symbol_info(&backend).await?;
        if let Some(symbol) = request.symbol.as_deref() {
            let normalized = symbol.trim().to_ascii_uppercase().replace('/', "");
            let expected =
                format!("{}{}", info.view.base_asset, info.view.quote_asset).to_ascii_uppercase();
            if !normalized.is_empty() && normalized != expected {
                return Err(ApiError::bad_request(format!(
                    "symbol {symbol:?} does not match target {} ({})",
                    info.view.target, expected
                )));
            }
        }
        let range_action =
            create_range_action(request.range_action.as_deref()).map_err(ApiError::bad_request)?;
        let now = now_ms();
        let client_strategy_id = request
            .client_strategy_id
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| format!("{}-{}-{now}", info.view.target, request.user_id));
        let params = LedgerGridParams {
            product: 0, // spot
            mode: 0,
            lower_price: request.lower_price.raw(),
            upper_price: request.upper_price.raw(),
            grid_count: request.grid_count,
            spacing: 0,
            quantity_per_grid: request.quantity_per_grid.raw(),
            leverage: 1,
            initial_position: 0,
            base_asset: info.view.base_asset_id,
            quote_asset: info.view.quote_asset_id,
            margin_asset: info.view.quote_asset_id,
            price_tick: info.price_tick.raw(),
            qty_step: info.base_lot.raw(),
            transfer_step: TRANSFER_STEP_RAW,
            min_qty: info.base_lot.raw(),
            max_grid_count: 200,
            allow_short: false,
            allow_cross_zero: false,
            max_leverage: 1,
            fee_buffer_bps: 2,
            initial_margin_rate_bps: 0,
            min_health_buffer: 0,
        };
        let risk = LedgerGridRisk {
            take_profit: request.take_profit_price.map(|price| price.raw()),
            stop_loss: request.stop_loss_price.map(|price| price.raw()),
            range_action,
            exit_slippage_bps: 50,
        };
        let response = ledger
            .grid_submit(
                request.user_id,
                LedgerCommand::CreateGrid {
                    client_strategy_id,
                    user: request.user_id,
                    target: backend.ledger_target,
                    symbol_id: info.symbol_id,
                    params,
                    risk,
                    reference_price: Some(request.reference_price),
                    trigger: None,
                    created_ts_ms: now,
                },
            )
            .await?;
        let LedgerOutcome::Grid { strategy_id, .. } = response.outcome else {
            return Err(ApiError::decode(
                "ledger returned an unexpected create_grid outcome",
            ));
        };
        self.grid_find(&info, ledger, request.user_id, strategy_id)
            .await
    }

    /// Pause/resume/stop/close a grid strategy owned by the user.
    pub async fn grid_action(
        &self,
        target: &str,
        strategy_id: u64,
        action: &str,
        request: GridActionRequest,
    ) -> Result<GridJson, ApiError> {
        let backend = self.backend(target)?;
        let ledger = backend.grid_ledger()?;
        let info = grid_symbol_info(&backend).await?;
        let (view, _) = ledger.grid_list(request.user_id).await?;
        if !view
            .grids
            .iter()
            .any(|grid| grid.strategy_id == strategy_id)
        {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                "grid_not_found",
                format!(
                    "grid strategy {strategy_id} was not found for user {}",
                    request.user_id
                ),
            ));
        }
        let command_id = request
            .client_command_id
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| format!("grid-{action}-{strategy_id}-{}", now_ms()));
        let command = match action {
            "pause" => LedgerCommand::FenceGrid {
                user: request.user_id,
                strategy_id,
                fence_target: 1,
                reason: 3,
                client_command_id: command_id,
            },
            "stop" => LedgerCommand::FenceGrid {
                user: request.user_id,
                strategy_id,
                fence_target: 2,
                reason: 4,
                client_command_id: command_id,
            },
            "close" => LedgerCommand::FenceGrid {
                user: request.user_id,
                strategy_id,
                fence_target: 3,
                reason: 5,
                client_command_id: command_id,
            },
            "resume" => LedgerCommand::ResumeGrid {
                user: request.user_id,
                strategy_id,
                client_command_id: command_id,
            },
            other => {
                return Err(ApiError::bad_request(format!(
                    "unknown grid action {other:?}; expected pause, resume, stop or close"
                )));
            }
        };
        ledger.grid_submit(request.user_id, command).await?;
        self.grid_find(&info, ledger, request.user_id, strategy_id)
            .await
    }

    /// Adds funds to or takes funds from a grid strategy while it runs.
    pub async fn grid_transfer(
        &self,
        target: &str,
        strategy_id: u64,
        direction: &str,
        request: GridTransferRequest,
    ) -> Result<GridJson, ApiError> {
        let backend = self.backend(target)?;
        let ledger = backend.grid_ledger()?;
        let info = grid_symbol_info(&backend).await?;
        let (view, _) = ledger.grid_list(request.user_id).await?;
        let current = view
            .grids
            .iter()
            .find(|grid| grid.strategy_id == strategy_id)
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "grid_not_found",
                    format!(
                        "grid strategy {strategy_id} was not found for user {}",
                        request.user_id
                    ),
                )
            })?;
        let asset = resolve_grid_asset(
            &request.asset,
            &info.view.base_asset,
            info.view.base_asset_id,
            &info.view.quote_asset,
            info.view.quote_asset_id,
        )
        .map_err(ApiError::bad_request)?;
        if request.amount <= Fixed::ZERO {
            return Err(ApiError::bad_request("transfer amount must be positive"));
        }
        let (direction_code, label) = match direction {
            "add" => (0u8, "add"),
            "take" => (1u8, "take"),
            other => {
                return Err(ApiError::bad_request(format!(
                    "unknown grid funds direction {other:?}; expected add or take"
                )));
            }
        };
        let client_transfer_id = request
            .client_transfer_id
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| format!("grid-{label}-{strategy_id}-{}", now_ms()));
        let expected_revision = request.expected_revision.or(Some(current.revision));
        ledger
            .grid_submit(
                request.user_id,
                LedgerCommand::TransferStrategyFund {
                    user: request.user_id,
                    strategy_id,
                    direction: direction_code,
                    asset,
                    amount: request.amount,
                    client_transfer_id,
                    expected_revision,
                },
            )
            .await?;
        self.grid_find(&info, ledger, request.user_id, strategy_id)
            .await
    }

    /// Updates the replicated grid policy on every shard of the target cell
    /// (lab/operator control).
    pub async fn grid_set_policy(
        &self,
        request: GridPolicyRequest,
    ) -> Result<GridPolicyJson, ApiError> {
        let backend = self.backend(&request.target)?;
        let ledger = backend.grid_ledger()?;
        let user = request.user_id.unwrap_or(0);
        ledger
            .grid_policy_all(LedgerCommand::SetGridPolicy {
                enabled: request.enabled,
                max_grids_per_user: request.max_grids_per_user,
                max_children_per_grid: request.max_children_per_grid,
                max_active_grids: request.max_active_grids,
            })
            .await?;
        let (view, _) = ledger.grid_list(user).await?;
        Ok(GridPolicyJson::from(&view.policy))
    }
}
