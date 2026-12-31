//! Grid trading BFF orchestration for the spot grid MVP.
//!
//! Grids run on existing spot targets (for example `gbpusd` and `spyiusd`).
//! The target's replicated symbol config provides asset ids, price tick and
//! lot step; child orders carry the target's engine symbol id and ledger
//! target. The ledger owns grid state, balances, holds and outbox records.

use super::*;
use crate::grid::GridActionRequest;
use crate::grid::GridCreateRequest;
use crate::grid::GridDetailJson;
use crate::grid::GridFillPage;
use crate::grid::GridJson;
use crate::grid::GridLevelJson;
use crate::grid::GridListJson;
use crate::grid::GridOrderPage;
use crate::grid::GridPnlJson;
use crate::grid::GridPolicyJson;
use crate::grid::GridPolicyRequest;
use crate::grid::GridRiskUpdateRequest;
use crate::grid::GridSymbolView;
use crate::grid::GridTargetJson;
use crate::grid::GridTransferPage;
use crate::grid::GridTransferRequest;
use crate::grid::create_range_action;
use crate::grid::filter_grid_fills;
use crate::grid::grid_fills_json;
use crate::grid::grid_json;
use crate::grid::grid_levels_json;
use crate::grid::grid_list_json;
use crate::grid::grid_orders_json;
use crate::grid::grid_pnl_json;
use crate::grid::grid_transfers_json;
use crate::grid::paginate_grid_orders;
use crate::grid::paginate_grid_transfers;
use crate::grid::resolve_grid_asset;
use crate::grid::sort_grid_fills_chronological;
use crate::history_projection::ProjectedFillRow;
use actix_web::http::StatusCode;
use matchengine_ledger::grid::GridParams as LedgerGridParams;
use matchengine_ledger::grid::GridRisk as LedgerGridRisk;
use matchengine_ledger::grid::GridView;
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
    let Some((best_bid, best_ask)) = backend.best_bid_ask().await else {
        return none;
    };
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

async fn grid_mid_price(backend: &EngineBackend) -> Option<Fixed> {
    let (best_bid, best_ask) = backend.best_bid_ask().await?;
    match (best_bid, best_ask) {
        (Some(bid), Some(ask)) => Some(Fixed::from_raw((bid.raw() + ask.raw()) / 2)),
        (Some(bid), None) => Some(bid),
        (None, Some(ask)) => Some(ask),
        (None, None) => None,
    }
}

impl EngineBackend {
    /// The spot ledger handle used by spot grid commands.
    pub(crate) fn grid_ledger(&self) -> Result<&LedgerEnforcement, ApiError> {
        if self.product != Product::Spot {
            return Err(ApiError::bad_request("grid MVP supports only spot targets"));
        }
        self.ledger
            .as_ref()
            .ok_or_else(|| ApiError::not_configured("target has no spot ledger"))
    }
}

impl DemoApp {
    /// Shared per-user grid list + policy read for read endpoints. Concurrent
    /// detail/orders/fills/pnl/transfers requests from one refresh wave join
    /// the same in-flight ledger read.
    async fn grid_list_shared(
        &self,
        backend: &std::sync::Arc<EngineBackend>,
        user_id: u64,
    ) -> Result<std::sync::Arc<(matchengine_ledger::grid::GridListView, u64)>, ApiError> {
        let key = (backend.id.clone(), user_id);
        crate::poll::coalesce_keyed(&self.grid_list_reads, key, {
            let backend = backend.clone();
            move || async move {
                let ledger = backend.grid_ledger()?;
                ledger.grid_list(user_id).await.map(std::sync::Arc::new)
            }
        })
        .await
    }

    /// Strategy-scoped order views shared by the detail and order-page reads.
    async fn grid_strategy_order_views(
        &self,
        backend: &std::sync::Arc<EngineBackend>,
        strategy_id: u64,
        user_id: u64,
    ) -> Result<std::sync::Arc<Vec<OrderView>>, ApiError> {
        let key = (backend.id.clone(), user_id, strategy_id);
        crate::poll::coalesce_keyed(&self.grid_order_reads, key, {
            let backend = backend.clone();
            move || async move {
                let ledger = backend.grid_ledger()?;
                Ok(std::sync::Arc::new(
                    ledger.orders_for_strategy(user_id, strategy_id).await?,
                ))
            }
        })
        .await
    }

    async fn grid_transfer_rows(
        &self,
        backend: &std::sync::Arc<EngineBackend>,
        user_id: u64,
        strategy_id: u64,
    ) -> Result<std::sync::Arc<Vec<matchengine_ledger::grid::GridTransferRecord>>, ApiError> {
        let key = (backend.id.clone(), user_id, strategy_id);
        crate::poll::coalesce_keyed(&self.grid_transfer_reads, key, {
            let backend = backend.clone();
            move || async move {
                let ledger = backend.grid_ledger()?;
                Ok(std::sync::Arc::new(
                    ledger.list_grid_transfers(user_id, strategy_id).await?,
                ))
            }
        })
        .await
    }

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

    async fn grid_lookup(
        &self,
        target: &str,
        user_id: u64,
        strategy_id: u64,
    ) -> Result<(std::sync::Arc<EngineBackend>, GridSymbolInfo, GridView), ApiError> {
        let backend = self.backend(target)?;
        backend.grid_ledger()?;
        let info = grid_symbol_info(&backend).await?;
        let shared = self.grid_list_shared(&backend, user_id).await?;
        let grid = shared
            .0
            .grids
            .iter()
            .find(|grid| {
                grid.strategy_id == strategy_id
                    && grid.owner_user_id == user_id
                    && grid.params.product == 0
                    && grid.params.base_asset == info.view.base_asset_id
                    && grid.params.quote_asset == info.view.quote_asset_id
            })
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "grid_not_found",
                    format!("grid strategy {strategy_id} was not found for user {user_id}"),
                )
            })?
            .clone();
        Ok((backend, info, grid))
    }

    async fn grid_strategy_orders(
        &self,
        backend: &std::sync::Arc<EngineBackend>,
        strategy_id: u64,
        user_id: u64,
    ) -> Result<Vec<crate::grid::GridOrderJson>, ApiError> {
        let views = self
            .grid_strategy_order_views(backend, strategy_id, user_id)
            .await?;
        Ok(grid_orders_json(&views, strategy_id))
    }

    async fn grid_strategy_fills(
        &self,
        backend: &std::sync::Arc<EngineBackend>,
        grid: &GridView,
        user_id: u64,
    ) -> Result<Option<Vec<ProjectedFillRow>>, ApiError> {
        let store = self.history_projection();
        if !store.is_enabled() {
            return Ok(None);
        }
        let Some(stream) = backend.history_projection_stream(user_id) else {
            return Ok(None);
        };
        let Some(filter) = backend.history_projection_filter(false) else {
            return Ok(None);
        };
        let Some((lower, upper)) = crate::grid::grid_order_id_bounds(grid.strategy_id) else {
            return Ok(Some(Vec::new()));
        };
        let key = (backend.id.clone(), user_id, grid.strategy_id);
        let store = store.clone();
        let stream = stream.to_string();
        let strategy_id = grid.strategy_id;
        crate::poll::coalesce_keyed(&self.grid_fill_reads, key, move || async move {
            let rows = store
                .fills_for_order_range(&stream, false, filter, user_id, lower, upper, None, None)
                .await?;
            let mut filtered = filter_grid_fills(&rows, strategy_id);
            sort_grid_fills_chronological(&mut filtered);
            Ok(Some(filtered))
        })
        .await
    }

    /// Strategy detail with the rebuilt ladder and dormant/working levels.
    pub async fn grid_detail(
        &self,
        target: &str,
        user_id: u64,
        strategy_id: u64,
    ) -> Result<GridDetailJson, ApiError> {
        let (backend, info, grid) = self.grid_lookup(target, user_id, strategy_id).await?;
        let orders = self
            .grid_strategy_orders(&backend, strategy_id, user_id)
            .await?;
        let levels = grid_levels_json(&grid, &orders);
        Ok(GridDetailJson {
            grid: grid_json(&grid, &info.view),
            levels,
        })
    }

    /// Current ladder levels for one strategy.
    pub async fn grid_levels(
        &self,
        target: &str,
        user_id: u64,
        strategy_id: u64,
    ) -> Result<Vec<GridLevelJson>, ApiError> {
        let (backend, _info, grid) = self.grid_lookup(target, user_id, strategy_id).await?;
        let orders = self
            .grid_strategy_orders(&backend, strategy_id, user_id)
            .await?;
        Ok(grid_levels_json(&grid, &orders))
    }

    /// Managed child orders for one strategy with optional filters/cursor.
    #[allow(clippy::too_many_arguments)]
    pub async fn grid_orders(
        &self,
        target: &str,
        user_id: u64,
        strategy_id: u64,
        level: Option<u32>,
        side: Option<&str>,
        state: Option<&str>,
        before_seq: Option<u64>,
        before_order_id: Option<u128>,
        limit: usize,
    ) -> Result<GridOrderPage, ApiError> {
        let (backend, _info, _grid) = self.grid_lookup(target, user_id, strategy_id).await?;
        let orders = self
            .grid_strategy_orders(&backend, strategy_id, user_id)
            .await?;
        Ok(paginate_grid_orders(
            orders,
            strategy_id,
            level,
            side,
            state,
            before_seq,
            before_order_id,
            limit,
        ))
    }

    /// Strategy fills from the history projection with replay PnL.
    pub async fn grid_fills(
        &self,
        target: &str,
        user_id: u64,
        strategy_id: u64,
        before_trade_id: Option<u64>,
        limit: usize,
    ) -> Result<GridFillPage, ApiError> {
        let (backend, info, grid) = self.grid_lookup(target, user_id, strategy_id).await?;
        let Some(rows) = self.grid_strategy_fills(&backend, &grid, user_id).await? else {
            return Ok(GridFillPage {
                strategy_id,
                fills: Vec::new(),
                has_more: false,
                next_before_trade_id: None,
                available: false,
            });
        };
        let mut fills = grid_fills_json(&rows, &grid, &info.view);
        fills.reverse();
        if let Some(before) = before_trade_id {
            fills.retain(|fill| {
                fill.trade_id
                    .parse::<u64>()
                    .is_ok_and(|trade_id| trade_id < before)
            });
        }
        let limit = limit.clamp(1, 500);
        let has_more = fills.len() > limit;
        fills.truncate(limit);
        let next_before_trade_id = has_more
            .then(|| {
                fills
                    .last()
                    .and_then(|fill| fill.trade_id.parse::<u64>().ok())
            })
            .flatten();
        Ok(GridFillPage {
            strategy_id,
            fills,
            has_more,
            next_before_trade_id,
            available: true,
        })
    }

    /// Realized/unrealized PnL summary for one strategy.
    pub async fn grid_pnl(
        &self,
        target: &str,
        user_id: u64,
        strategy_id: u64,
        mark_price: Option<Fixed>,
    ) -> Result<GridPnlJson, ApiError> {
        let (backend, info, grid) = self.grid_lookup(target, user_id, strategy_id).await?;
        let fills = self
            .grid_strategy_fills(&backend, &grid, user_id)
            .await?
            .unwrap_or_default();
        let transfers = self
            .grid_transfer_rows(&backend, user_id, strategy_id)
            .await?;
        let mark = match mark_price {
            Some(mark) => Some(mark),
            None => match grid_mid_price(&backend).await {
                Some(mark) => Some(mark),
                None => grid.reference.map(Fixed::from_raw),
            },
        };
        Ok(grid_pnl_json(
            &grid,
            &info.view,
            &fills,
            mark,
            transfers.len() as u32,
        ))
    }

    /// Parent↔strategy transfer history for one strategy, newest first.
    pub async fn grid_transfers(
        &self,
        target: &str,
        user_id: u64,
        strategy_id: u64,
        before_seq: Option<u64>,
        limit: usize,
    ) -> Result<GridTransferPage, ApiError> {
        let (backend, info, _grid) = self.grid_lookup(target, user_id, strategy_id).await?;
        let rows = self
            .grid_transfer_rows(&backend, user_id, strategy_id)
            .await?;
        let mapped = grid_transfers_json(&rows, &info.view);
        Ok(paginate_grid_transfers(
            mapped,
            strategy_id,
            before_seq,
            limit,
        ))
    }

    /// Lists the user's grids for one spot target plus the replicated policy
    /// and target symbol metadata.
    pub async fn grid_list(&self, target: &str, user_id: u64) -> Result<GridListJson, ApiError> {
        let backend = self.backend(target)?;
        backend.grid_ledger()?;
        let info = grid_symbol_info(&backend).await?;
        let shared = self.grid_list_shared(&backend, user_id).await?;
        let mut view = shared.0.clone();
        let seq = shared.1;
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
        let (reference_price, trigger) = match (
            request.reference_price,
            request.start_trigger_price,
            request.start_trigger_direction.as_deref(),
        ) {
            (Some(reference), None, None) => (Some(reference), None),
            (None, Some(price), Some(direction)) => {
                let direction = match direction.trim().to_ascii_lowercase().as_str() {
                    "above" => matchengine_ledger::grid::TRIGGER_ABOVE,
                    "below" => matchengine_ledger::grid::TRIGGER_BELOW,
                    other => {
                        return Err(ApiError::bad_request(format!(
                            "unknown start trigger direction {other:?}; expected above or below"
                        )));
                    }
                };
                (
                    None,
                    Some(matchengine_ledger::grid::GridTrigger {
                        price: price.raw(),
                        direction,
                    }),
                )
            }
            (Some(_), Some(_), _) => {
                return Err(ApiError::bad_request(
                    "reference_price and start_trigger_price are mutually exclusive",
                ));
            }
            (None, Some(_), None) => {
                return Err(ApiError::bad_request(
                    "start_trigger_price requires start_trigger_direction",
                ));
            }
            (None, None, _) => {
                return Err(ApiError::bad_request(
                    "reference_price or start_trigger_price is required",
                ));
            }
            (Some(_), None, Some(_)) => {
                return Err(ApiError::bad_request(
                    "start_trigger_direction requires start_trigger_price",
                ));
            }
        };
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
                    reference_price,
                    trigger,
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

    fn grid_action_command(
        action: &str,
        user: u64,
        strategy_id: u64,
        command_id: String,
    ) -> Result<LedgerCommand, ApiError> {
        let command = match action {
            "pause" => LedgerCommand::FenceGrid {
                user,
                strategy_id,
                fence_target: 1,
                reason: 3,
                client_command_id: command_id,
            },
            "stop" => LedgerCommand::FenceGrid {
                user,
                strategy_id,
                fence_target: 2,
                reason: 4,
                client_command_id: command_id,
            },
            "close" => LedgerCommand::FenceGrid {
                user,
                strategy_id,
                fence_target: 3,
                reason: 5,
                client_command_id: command_id,
            },
            "resume" => LedgerCommand::ResumeGrid {
                user,
                strategy_id,
                client_command_id: command_id,
            },
            "reconcile" => LedgerCommand::ReconcileGridChildren { user, strategy_id },
            other => {
                return Err(ApiError::bad_request(format!(
                    "unknown grid action {other:?}; expected pause, resume, stop, close or reconcile"
                )));
            }
        };
        Ok(command)
    }

    /// Pause/resume/stop/close a grid strategy owned by the user, or reconcile
    /// its child-order bookkeeping after missed terminal events.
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
        let command = Self::grid_action_command(action, request.user_id, strategy_id, command_id)?;
        ledger.grid_submit(request.user_id, command).await?;
        self.grid_find(&info, ledger, request.user_id, strategy_id)
            .await
    }

    /// Revisioned TP/SL/range-action edit. Omitted fields stay unchanged and
    /// an explicit `null` clears a field; the ledger validates the rest.
    pub async fn grid_update_risk(
        &self,
        target: &str,
        strategy_id: u64,
        request: GridRiskUpdateRequest,
    ) -> Result<GridJson, ApiError> {
        if request.take_profit_price.is_none()
            && request.stop_loss_price.is_none()
            && request.range_action.is_none()
        {
            return Err(ApiError::bad_request(
                "at least one of take_profit_price, stop_loss_price or range_action is required",
            ));
        }
        let (backend, info, current) = self
            .grid_lookup(target, request.user_id, strategy_id)
            .await?;
        let ledger = backend.grid_ledger()?;
        let tick = info.price_tick.raw();
        let take_profit = request
            .take_profit_price
            .map(|value| value.map(|price| price.raw()));
        let stop_loss = request
            .stop_loss_price
            .map(|value| value.map(|price| price.raw()));
        let range_action = match request.range_action {
            None => None,
            Some(None) => Some(None),
            Some(Some(name)) => {
                let code = match name.trim().to_ascii_lowercase().as_str() {
                    "pause" => 0,
                    "close" => 1,
                    _ => {
                        return Err(ApiError::bad_request(format!(
                            "unsupported range_action {name:?}; expected pause, close or null"
                        )));
                    }
                };
                Some(Some(code))
            }
        };
        let mut effective = current.risk;
        if let Some(value) = take_profit {
            effective.take_profit = value;
        }
        if let Some(value) = stop_loss {
            effective.stop_loss = value;
        }
        if let Some(value) = range_action {
            effective.range_action = value;
        }
        for (label, value) in [
            ("take_profit_price", effective.take_profit),
            ("stop_loss_price", effective.stop_loss),
        ] {
            let Some(price) = value else {
                continue;
            };
            if price <= 0 {
                return Err(ApiError::bad_request(format!("{label} must be positive")));
            }
            if tick <= 0 || price % tick != 0 {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "grid_precision",
                    format!("{label} must align to the {} price tick", info.price_tick),
                ));
            }
        }
        if let Some(reference) = current
            .reference
            .or(current.trigger.map(|trigger| trigger.price))
        {
            let short = current.params.mode == 1;
            if effective.take_profit.is_some_and(|price| {
                if short {
                    price >= reference
                } else {
                    price <= reference
                }
            }) {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "grid_invalid",
                    if short {
                        "take_profit_price must be below the reference for a short grid"
                    } else {
                        "take_profit_price must be above the reference for a long grid"
                    },
                ));
            }
            if effective.stop_loss.is_some_and(|price| {
                if short {
                    price <= reference
                } else {
                    price >= reference
                }
            }) {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "grid_invalid",
                    if short {
                        "stop_loss_price must be above the reference for a short grid"
                    } else {
                        "stop_loss_price must be below the reference for a long grid"
                    },
                ));
            }
        }
        ledger
            .grid_submit(
                request.user_id,
                LedgerCommand::UpdateGridRisk {
                    user: request.user_id,
                    strategy_id,
                    take_profit,
                    stop_loss,
                    range_action,
                    expected_revision: request.expected_revision,
                },
            )
            .await?;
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
            .grid_policy_all(LedgerCommand::SetGridAdmissionPolicy {
                enabled: request.enabled,
                max_grids_per_user: request.max_grids_per_user,
                max_children_per_grid: request.max_children_per_grid,
                max_active_grids: request.max_active_grids,
                max_grids_per_symbol: request.max_grids_per_symbol,
                max_same_fingerprint: request.max_same_fingerprint,
                max_trigger_bucket: request.max_trigger_bucket,
                max_tp_sl_bucket: request.max_tp_sl_bucket,
                price_bucket_ticks: request.price_bucket_ticks,
                max_grid_children_per_user: request.max_grid_children_per_user,
                max_grid_children_per_symbol: request.max_grid_children_per_symbol,
                reserved_risk_slots: request.reserved_risk_slots,
                entries_enabled: request.entries_enabled,
            })
            .await?;
        let (view, _) = ledger.grid_list(user).await?;
        Ok(GridPolicyJson::from(&view.policy))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_action_commands_cover_lifecycle_and_reconcile() {
        assert!(matches!(
            DemoApp::grid_action_command("pause", 7, 3, "pause-1".into()),
            Ok(LedgerCommand::FenceGrid {
                fence_target: 1,
                reason: 3,
                ..
            })
        ));
        assert!(matches!(
            DemoApp::grid_action_command("stop", 7, 3, "stop-1".into()),
            Ok(LedgerCommand::FenceGrid {
                fence_target: 2,
                reason: 4,
                ..
            })
        ));
        assert!(matches!(
            DemoApp::grid_action_command("close", 7, 3, "close-1".into()),
            Ok(LedgerCommand::FenceGrid {
                fence_target: 3,
                reason: 5,
                ..
            })
        ));
        assert!(matches!(
            DemoApp::grid_action_command("resume", 7, 3, "resume-1".into()),
            Ok(LedgerCommand::ResumeGrid { .. })
        ));
        assert_eq!(
            DemoApp::grid_action_command("reconcile", 7, 3, "unused".into()).unwrap(),
            LedgerCommand::ReconcileGridChildren {
                user: 7,
                strategy_id: 3
            }
        );
        assert!(DemoApp::grid_action_command("bogus", 7, 3, "bad".into()).is_err());
    }
}
