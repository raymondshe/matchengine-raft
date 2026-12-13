//! Native options BFF surface (`/options/v1`) and shared market-data helpers.
//!
//! The routes are thin projections over the options ledger and pricer. Order
//! mutations always reserve premium/margin in the ledger first; the
//! `options-dispatcher` performs the engine write. Public market data is read
//! from the engine's replicated depth/last-trade/event window and, when
//! configured, from the market-data service for kline history.

use std::collections::HashMap;
use std::time::Duration;
use std::time::Instant;

use actix_web::HttpResponse;
use actix_web::get;
use actix_web::post;
use actix_web::web::Data;
use actix_web::web::Json;
use actix_web::web::Path;
use actix_web::web::Query;
use serde::Deserialize;
use serde::Serialize;

use matchengine_options_ledger::risk::ChainPage;
use matchengine_options_ledger::risk::ChainRow;
use matchengine_options_ledger::types::OptionAccountRisk;
use matchengine_options_ledger::types::OptionContractSpec;
use matchengine_options_ledger::types::OptionPositionView;
use matchengine_options_ledger::types::OptionRight;
use matchengine_options_ledger::types::OrderView;
use matchengine_raft::match_result::EventId;
use matchengine_raft::match_result::MatchEvent;
use matchengine_raft::match_result::MatchEventKind;
use matchengine_raft::order_book::DepthLevel;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::TimeInForce;

use crate::api::api_error;
use crate::options_flow::now_ms;
use crate::options_flow::option_api_symbol;
use crate::options_flow::parse_margin_mode;
use crate::options_flow::parse_side;
use crate::options_flow::parse_tif;
use crate::state::ApiError;
use crate::state::DemoApp;
use crate::state::EngineBackend;

const MAX_WAIT_MS: u64 = 300_000;

#[derive(Deserialize, Default)]
pub struct TargetQuery {
    #[serde(default)]
    pub target: Option<String>,
    /// Public option symbol; preferred over the internal target id.
    #[serde(default)]
    pub symbol: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct UserQuery {
    #[serde(default)]
    pub target: Option<String>,
    /// Public option symbol; preferred over the internal target id.
    #[serde(default)]
    pub symbol: Option<String>,
    pub user_id: u64,
}

#[derive(Deserialize, Default)]
pub struct ChainQuery {
    #[serde(default)]
    pub target: Option<String>,
    /// Public option symbol; preferred over the internal target id.
    #[serde(default)]
    pub symbol: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    pub expiry_ts: Option<u64>,
    pub right: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct OrdersQuery {
    #[serde(default)]
    pub target: Option<String>,
    /// Public option symbol; preferred over the internal target id.
    #[serde(default)]
    pub symbol: Option<String>,
    pub user_id: u64,
    #[serde(default)]
    pub open: bool,
    pub limit: Option<usize>,
}

#[derive(Deserialize, Default)]
pub struct QuoteQuery {
    #[serde(default)]
    pub target: Option<String>,
    /// Public option symbol; preferred over the internal target id.
    #[serde(default)]
    pub symbol: Option<String>,
    pub user_id: u64,
    pub side: String,
    pub price: Fixed,
    pub volume: Fixed,
    #[serde(default)]
    pub reduce_only: bool,
    pub margin_mode: Option<String>,
    pub leverage: Option<u32>,
}

#[derive(Deserialize)]
pub struct PlaceTicket {
    pub user_id: u64,
    #[serde(default)]
    pub target: String,
    /// Public option symbol; preferred over the internal target id.
    #[serde(default)]
    pub symbol: Option<String>,
    pub side: String,
    pub price: Fixed,
    pub volume: Fixed,
    #[serde(default)]
    pub reduce_only: bool,
    #[serde(default)]
    pub margin_mode: Option<String>,
    #[serde(default)]
    pub leverage: Option<u32>,
    #[serde(default)]
    pub expected_risk_epoch: Option<u64>,
    #[serde(default)]
    pub max_initial_margin: Option<Fixed>,
    #[serde(default)]
    pub client_order_id: Option<String>,
    #[serde(default)]
    pub tif: Option<String>,
    #[serde(default)]
    pub post_only: bool,
    #[serde(default)]
    pub wait_ms: Option<u64>,
}

#[derive(Deserialize)]
pub struct AmendTicket {
    pub price: Fixed,
    pub volume: Fixed,
}

/// Resolve an options target by public symbol first, then by internal id.
/// The terminal sends the symbol; target files and scripts may still use the
/// internal id.
async fn options_backend_for(
    app: &DemoApp,
    target: Option<&str>,
    symbol: Option<&str>,
) -> Result<std::sync::Arc<crate::state::EngineBackend>, ApiError> {
    if let Some(symbol) = symbol.map(str::trim).filter(|symbol| !symbol.is_empty()) {
        // A catalog-backed target resolves the contract symbol locally. Older
        // target files expose the lowercase target id as their public id, so a
        // failed symbol probe falls back to the id lookup instead of a 404.
        if let Ok(backend) = app.options_backend_by_symbol(symbol).await {
            return Ok(backend);
        }
        return app.options_backend(symbol);
    }
    app.options_backend(target.unwrap_or(""))
}

#[derive(Serialize)]
pub struct OptionsPending {
    pub schema_version: u8,
    pub target: String,
    pub order_id: String,
    pub intent_id: String,
    pub state: String,
    pub bound: bool,
    pub engine_sequence: Option<u64>,
    pub available: Fixed,
    pub held: Fixed,
    pub status_url: String,
    pub message: String,
}

#[get("/options/v1/contract")]
pub async fn contract_handler(app: Data<DemoApp>, query: Query<TargetQuery>) -> HttpResponse {
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    match options.contract().await {
        Ok(spec) => HttpResponse::Ok().json(contract_json(backend.as_ref(), &spec)),
        Err(error) => api_error(error),
    }
}

#[get("/options/v1/chain")]
pub async fn chain_handler(app: Data<DemoApp>, query: Query<ChainQuery>) -> HttpResponse {
    let right = match query.right.as_deref() {
        None | Some("") => None,
        Some("call") | Some("CALL") => Some(OptionRight::Call),
        Some("put") | Some("PUT") => Some(OptionRight::Put),
        Some(other) => {
            return api_error(ApiError::bad_request(format!(
                "invalid right {other:?}; expected call or put"
            )));
        }
    };
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    match options
        .chain(
            query.limit.unwrap_or(50),
            query.offset.unwrap_or(0),
            query.expiry_ts,
            right,
        )
        .await
    {
        Ok(page) => HttpResponse::Ok().json(chain_view(backend.as_ref(), page)),
        Err(error) => api_error(error),
    }
}

#[get("/options/v1/mark")]
pub async fn mark_handler(app: Data<DemoApp>, query: Query<TargetQuery>) -> HttpResponse {
    match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
        Ok(backend) => match mark_json(backend.as_ref()).await {
            Ok(value) => HttpResponse::Ok().json(value),
            Err(error) => api_error(error),
        },
        Err(error) => api_error(error),
    }
}

#[get("/options/v1/orders")]
pub async fn orders_handler(app: Data<DemoApp>, query: Query<OrdersQuery>) -> HttpResponse {
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    match options
        .orders(
            query.user_id,
            query.open,
            query.limit.unwrap_or(64).clamp(1, 512),
        )
        .await
    {
        Ok(rows) => HttpResponse::Ok().json(rows),
        Err(error) => api_error(error),
    }
}

#[post("/options/v1/orders")]
pub async fn place_handler(app: Data<DemoApp>, ticket: Json<PlaceTicket>) -> HttpResponse {
    let ticket = ticket.into_inner();
    let backend =
        match options_backend_for(&app, Some(&ticket.target), ticket.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    let side = match parse_side(&ticket.side) {
        Ok(side) => side,
        Err(error) => return api_error(error),
    };
    let leverage = ticket.leverage.unwrap_or(0);
    let margin_mode = match parse_margin_mode(ticket.margin_mode.as_deref(), leverage) {
        Ok(mode) => mode,
        Err(error) => return api_error(error),
    };
    let tif = match parse_tif(ticket.tif.as_deref(), ticket.post_only) {
        Ok(tif) => tif,
        Err(error) => return api_error(error),
    };
    let intent = match options
        .place_intent(
            ticket.user_id,
            ticket.client_order_id.as_deref(),
            side,
            ticket.price,
            ticket.volume,
            margin_mode,
            leverage,
            ticket.reduce_only,
            ticket.expected_risk_epoch.unwrap_or(0),
            ticket.max_initial_margin.unwrap_or(Fixed::ZERO),
            tif,
            ticket.post_only,
        )
        .await
    {
        Ok(intent) => intent,
        Err(error) => return api_error(error),
    };
    let wait = ticket.wait_ms.unwrap_or(0).min(MAX_WAIT_MS);
    let view = match wait_for_bound(options, intent.order_id, wait).await {
        Ok(view) => view,
        Err(error) => return api_error(error),
    };
    let bound = view
        .as_ref()
        .is_some_and(|view| view.order.engine_sequence.is_some());
    let state = view.as_ref().map_or(intent.state, |view| view.order.state);
    let body = OptionsPending {
        schema_version: 1,
        target: backend.public_id(),
        order_id: intent.order_id.to_string(),
        intent_id: intent.order_id.to_string(),
        state: state.as_str().to_string(),
        bound,
        engine_sequence: view.as_ref().and_then(|view| view.order.engine_sequence),
        available: intent.available,
        held: intent.held,
        status_url: format!(
            "/options/v1/orders/{}?symbol={}",
            intent.order_id,
            backend.public_id()
        ),
        message: if bound {
            "intent bound to the engine".to_string()
        } else {
            "durable intent accepted; options-dispatcher will write the engine".to_string()
        },
    };
    let status = if bound {
        actix_web::http::StatusCode::OK
    } else {
        actix_web::http::StatusCode::ACCEPTED
    };
    HttpResponse::build(status)
        .insert_header(("Location", body.status_url.clone()))
        .insert_header(("Retry-After", "1"))
        .json(body)
}

#[get("/options/v1/orders/{order_id}")]
pub async fn order_handler(
    app: Data<DemoApp>,
    order_id: Path<String>,
    query: Query<TargetQuery>,
) -> HttpResponse {
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    let Ok(order_id) = order_id.into_inner().parse::<u128>() else {
        return api_error(ApiError::bad_request("invalid options order id"));
    };
    match options.order(order_id).await {
        Ok(Some(view)) => HttpResponse::Ok().json(view),
        Ok(None) => api_error(ApiError::new(
            actix_web::http::StatusCode::NOT_FOUND,
            "options_unknown_order",
            "unknown options order",
        )),
        Err(error) => api_error(error),
    }
}

#[actix_web::delete("/options/v1/orders/{order_id}")]
pub async fn cancel_handler(
    app: Data<DemoApp>,
    order_id: Path<String>,
    query: Query<TargetQuery>,
) -> HttpResponse {
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    let Ok(order_id) = order_id.into_inner().parse::<u128>() else {
        return api_error(ApiError::bad_request("invalid options order id"));
    };
    match options.cancel_intent(order_id).await {
        Ok(view) => HttpResponse::Accepted()
            .insert_header(("Retry-After", "1"))
            .json(view),
        Err(error) => api_error(error),
    }
}

#[post("/options/v1/orders/{order_id}/amend")]
pub async fn amend_handler(
    app: Data<DemoApp>,
    order_id: Path<String>,
    query: Query<TargetQuery>,
    ticket: Json<AmendTicket>,
) -> HttpResponse {
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    let Ok(order_id) = order_id.into_inner().parse::<u128>() else {
        return api_error(ApiError::bad_request("invalid options order id"));
    };
    match options
        .amend_intent(order_id, ticket.price, ticket.volume)
        .await
    {
        Ok(view) => HttpResponse::Accepted()
            .insert_header(("Retry-After", "1"))
            .json(view),
        Err(error) => api_error(error),
    }
}

#[get("/options/v1/state")]
pub async fn state_handler(app: Data<DemoApp>, query: Query<UserQuery>) -> HttpResponse {
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    match options.user_state(query.user_id).await {
        Ok(state) => match options.contract().await {
            Ok(spec) => HttpResponse::Ok().json(serde_json::json!({
                "schemaVersion": 1,
                "target": backend.public_id(),
                "user": query.user_id,
                "symbol": option_api_symbol(backend.options_underlying(), &spec),
                "contract": spec,
                "state": state,
            })),
            Err(error) => api_error(error),
        },
        Err(error) => api_error(error),
    }
}

#[get("/options/v1/overview")]
pub async fn overview_handler(app: Data<DemoApp>, query: Query<UserQuery>) -> HttpResponse {
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    match options.user_overview(query.user_id, 200, 64).await {
        Ok(overview) => HttpResponse::Ok().json(serde_json::json!({
            "schemaVersion": 1,
            "target": backend.public_id(),
            "user": query.user_id,
            "overview": overview,
        })),
        Err(error) => api_error(error),
    }
}

#[get("/options/v1/account")]
pub async fn account_handler(app: Data<DemoApp>, query: Query<UserQuery>) -> HttpResponse {
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    match options.user_state(query.user_id).await {
        Ok(state) => match options.contract().await {
            Ok(spec) => HttpResponse::Ok().json(serde_json::json!({
                "target": backend.public_id(),
                "user": query.user_id,
                "asset": spec.settlement_asset,
                "account": state.account,
                "margin": state.margin,
                "mark": state.mark,
                "seq": state.seq,
            })),
            Err(error) => api_error(error),
        },
        Err(error) => api_error(error),
    }
}

#[get("/options/v1/positions")]
pub async fn positions_handler(app: Data<DemoApp>, query: Query<UserQuery>) -> HttpResponse {
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    match options.positions(query.user_id).await {
        Ok(rows) => HttpResponse::Ok().json(rows),
        Err(error) => api_error(error),
    }
}

#[get("/options/v1/margin")]
pub async fn margin_handler(app: Data<DemoApp>, query: Query<UserQuery>) -> HttpResponse {
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    match options.margin(query.user_id).await {
        Ok(margin) => HttpResponse::Ok().json(margin),
        Err(error) => api_error(error),
    }
}

#[get("/options/v1/margin/quote")]
pub async fn margin_quote_handler(app: Data<DemoApp>, query: Query<QuoteQuery>) -> HttpResponse {
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    let side = match parse_side(&query.side) {
        Ok(side) => side,
        Err(error) => return api_error(error),
    };
    let leverage = query.leverage.unwrap_or(0);
    let margin_mode = match parse_margin_mode(query.margin_mode.as_deref(), leverage) {
        Ok(mode) => mode,
        Err(error) => return api_error(error),
    };
    match options
        .margin_quote(
            query.user_id,
            side,
            query.price,
            query.volume,
            query.reduce_only,
            margin_mode,
            leverage,
        )
        .await
    {
        Ok(quote) => HttpResponse::Ok().json(quote),
        Err(error) => api_error(error),
    }
}

#[get("/options/v1/settlement")]
pub async fn settlement_handler(app: Data<DemoApp>, query: Query<UserQuery>) -> HttpResponse {
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    match options.user_state(query.user_id).await {
        Ok(state) => HttpResponse::Ok().json(serde_json::json!({
            "target": backend.public_id(),
            "user": query.user_id,
            "settlement": state.settlement,
        })),
        Err(error) => api_error(error),
    }
}

#[post("/options/v1/orders/cancel-all")]
pub async fn cancel_all_handler(app: Data<DemoApp>, query: Query<UserQuery>) -> HttpResponse {
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    match options.cancel_all(query.user_id, 128).await {
        Ok(cancelled) => HttpResponse::Accepted().json(serde_json::json!({
            "target": backend.public_id(),
            "cancelled": cancelled.iter().map(u128::to_string).collect::<Vec<_>>(),
        })),
        Err(error) => api_error(error),
    }
}

/// Human-readable quote/premium asset for the native contract read. The
/// ledger stores numeric asset ids; the terminal and `/eapi` display the
/// backend's underlying/quote convention (USD or the USDT/USDC suffix).
fn option_quote_asset(backend: &EngineBackend) -> String {
    let underlying = backend.options_underlying().to_ascii_uppercase();
    for suffix in ["USDT", "USDC"] {
        if underlying.ends_with(suffix) {
            return suffix.to_string();
        }
    }
    "USD".to_string()
}

fn contract_json(backend: &EngineBackend, spec: &OptionContractSpec) -> serde_json::Value {
    serde_json::json!({
        "contractId": spec.contract_id,
        "target": spec.target,
        "symbolId": spec.symbol_id,
        "symbol": option_api_symbol(backend.options_underlying(), spec),
        "underlying": crate::options_flow::api_underlying(backend.options_underlying()),
        "underlyingId": spec.underlying_id,
        "strike": spec.strike,
        "right": spec.right.as_str(),
        "expiryTs": spec.expiry_ts,
        "lastTradeTs": spec.last_trade_ts,
        "settlementTs": spec.settlement_ts,
        "multiplier": spec.contract_multiplier,
        "priceTick": spec.price_tick,
        "qtyStep": spec.qty_step,
        "minOrder": spec.min_order,
        "maxOrder": spec.max_order,
        "maxPosition": spec.max_position,
        "status": spec.status.as_str(),
        "autoExercise": spec.auto_exercise,
        "priceBandBps": spec.price_band_bps,
        "maxLeverage": spec.max_leverage,
        "makerFeeRate": spec.maker_fee_rate,
        "takerFeeRate": spec.taker_fee_rate,
        "settlementAsset": option_quote_asset(backend),
        "quoteAsset": option_quote_asset(backend),
    })
}

#[derive(Serialize)]
struct ChainRowView {
    symbol: String,
    option_side: &'static str,
    #[serde(flatten)]
    row: ChainRow,
}

#[derive(Serialize)]
struct ChainPageView {
    total: usize,
    offset: usize,
    limit: usize,
    contracts: Vec<ChainRowView>,
}

fn chain_view(backend: &EngineBackend, page: ChainPage) -> ChainPageView {
    ChainPageView {
        total: page.total,
        offset: page.offset,
        limit: page.limit,
        contracts: page
            .contracts
            .into_iter()
            .map(|row| ChainRowView {
                symbol: crate::options_flow::option_symbol_parts(
                    backend.options_underlying(),
                    row.expiry_ts,
                    row.strike,
                    row.right,
                ),
                option_side: match row.right {
                    OptionRight::Call => "CALL",
                    OptionRight::Put => "PUT",
                },
                row,
            })
            .collect(),
    }
}

pub(crate) async fn mark_json(backend: &EngineBackend) -> Result<serde_json::Value, ApiError> {
    let options = backend.options_required()?;
    let spec = options.contract().await?;
    // One pricer read supplies both the selected contract mark and the
    // underlying index. The ledger mark remains the fallback when the pricer
    // is unavailable, so the chain/ticket still render a degraded view.
    let pricer_mark = if let Some(pricer) = options.pricer() {
        pricer.mark(spec.underlying_id).await.ok()
    } else {
        None
    };
    let entry = pricer_mark.as_ref().and_then(|snapshot| {
        snapshot
            .marks
            .iter()
            .find(|entry| entry.contract == spec.contract_id)
            .copied()
    });
    // The pricer entry is the primary mark; read the replicated ledger mark
    // only when the pricer has no entry for this contract. A pricer-backed
    // response therefore makes no ledger `mark` read, and the checkpoint is
    // only needed for a ledger-only cell.
    let ledger_mark = if entry.is_none() {
        options.mark().await?
    } else {
        None
    };
    let checkpoint = if entry.is_none() && pricer_mark.is_none() {
        options
            .risk_checkpoint(spec.underlying_id)
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    let mark = entry.map_or_else(
        || ledger_mark.map_or(Fixed::ZERO, |mark| mark.mark),
        |entry| entry.mark,
    );
    let band = if mark > Fixed::ZERO {
        mark * Fixed::from_units(i128::from(spec.price_band_bps)) / Fixed::from_units(10_000)
    } else {
        Fixed::ZERO
    };
    Ok(serde_json::json!({
        "symbol": option_api_symbol(backend.options_underlying(), &spec),
        "contract": spec.contract_id,
        "markPrice": mark,
        "bidIV": entry.map_or(Fixed::ZERO, |entry| entry.bid_iv.unwrap_or(Fixed::ZERO)),
        "askIV": entry.map_or(Fixed::ZERO, |entry| entry.ask_iv.unwrap_or(Fixed::ZERO)),
        "markIV": entry.map_or_else(|| ledger_mark.map_or(Fixed::ZERO, |mark| mark.iv), |entry| entry.iv),
        "delta": entry.map_or(Fixed::ZERO, |entry| entry.delta),
        "theta": entry.map_or(Fixed::ZERO, |entry| entry.theta),
        "gamma": entry.map_or(Fixed::ZERO, |entry| entry.gamma),
        "vega": entry.map_or(Fixed::ZERO, |entry| entry.vega),
        "rho": entry.map_or(Fixed::ZERO, |entry| entry.rho),
        "stressInitialMargin": entry.map_or_else(|| ledger_mark.map_or(Fixed::ZERO, |mark| mark.stress_im_per_contract), |entry| entry.stress_im_per_contract),
        "stressMaintenanceMargin": entry.map_or_else(|| ledger_mark.map_or(Fixed::ZERO, |mark| mark.stress_mm_per_contract), |entry| entry.stress_mm_per_contract),
        "highPriceLimit": mark + band,
        "lowPriceLimit": (mark - band).max(Fixed::ZERO),
        "riskFreeInterest": Fixed::ZERO,
        // Additive fields for the chain-first terminal: the underlying strip
        // and its freshness. Zero/false keeps an older ledger-only target
        // compatible with the existing response.
        "underlyingPrice": pricer_mark
            .as_ref()
            .map_or_else(|| checkpoint.as_ref().map_or(Fixed::ZERO, |checkpoint| checkpoint.underlying_price), |snapshot| snapshot.underlying_price),
        "underlyingTsMs": pricer_mark
            .as_ref()
            .map_or_else(|| checkpoint.as_ref().map_or(0, |checkpoint| checkpoint.ts_ms), |snapshot| snapshot.ts_ms),
        "healthy": pricer_mark
            .as_ref()
            .map_or_else(|| checkpoint.as_ref().is_some_and(|checkpoint| checkpoint.underlying_price > Fixed::ZERO), |snapshot| snapshot.healthy),
        "tsMs": now_ms(),
    }))
}

pub(crate) async fn wait_for_bound(
    options: &crate::options_flow::OptionsEnforcement,
    order_id: u128,
    wait_ms: u64,
) -> Result<Option<OrderView>, ApiError> {
    let deadline = Instant::now() + Duration::from_millis(wait_ms.min(MAX_WAIT_MS));
    let mut last = None;
    loop {
        if let Some(view) = options.order(order_id).await? {
            let done = view.order.engine_sequence.is_some() || view.order.state.is_terminal();
            last = Some(view);
            if done || Instant::now() >= deadline {
                return Ok(last);
            }
        }
        if Instant::now() >= deadline {
            return Ok(last);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// One aggregated engine depth snapshot for the options contract.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct EngineDepth {
    pub bids: Vec<DepthLevel>,
    pub asks: Vec<DepthLevel>,
}

pub(crate) async fn engine_depth(backend: &EngineBackend) -> Result<EngineDepth, ApiError> {
    let raw = backend.engine_client().read("orderbook_depth:200").await?;
    serde_json::from_str(&raw)
        .map_err(|error| ApiError::decode(format!("decode engine depth: {error}")))
}

pub(crate) async fn last_trade(backend: &EngineBackend) -> Result<Option<Fixed>, ApiError> {
    let raw = backend
        .engine_client()
        .read("orderbook_last_trade_price")
        .await?;
    serde_json::from_str(&raw)
        .map_err(|error| ApiError::decode(format!("decode last trade price: {error}")))
}

pub(crate) async fn book_sequence(backend: &EngineBackend) -> Result<u64, ApiError> {
    let raw = backend.engine_client().read("orderbook_sequence").await?;
    raw.trim()
        .parse()
        .map_err(|error| ApiError::decode(format!("decode book sequence: {error}")))
}

/// Recent replicated match events, newest-last. The fetch is bounded to the
/// last ~5,000 log indices and five 1,000-event pages, which is enough for the
/// public trades/ticker views without scanning the full retained window.
pub(crate) async fn recent_events(backend: &EngineBackend) -> Result<Vec<MatchEvent>, ApiError> {
    let client = backend.engine_client();
    let status = client.events_status().await?;
    let Some(last) = status.last_event_id else {
        return Ok(Vec::new());
    };
    let mut after = Some(EventId {
        log_index: last.log_index.saturating_sub(5_000),
        ordinal: 0,
    });
    let mut events = Vec::new();
    for _ in 0..5 {
        let page = client.events(after, 1_000, 0).await?;
        events.extend(page.events);
        if !page.has_more {
            break;
        }
        match page.next_after {
            Some(next) if Some(next) != after => after = Some(next),
            _ => break,
        }
    }
    Ok(events)
}

pub(crate) fn fills(events: &[MatchEvent]) -> Vec<&MatchEvent> {
    events
        .iter()
        .filter(|event| event.kind == MatchEventKind::Fill)
        .collect()
}

/// Public trade time. `MatchEvent` carries the deterministic event id but no
/// wall clock; the BFF stamps the read time, which is close because the engine
/// event window is consumed immediately after apply.
pub(crate) fn fill_time(event: &MatchEvent) -> u64 {
    let _ = event;
    now_ms()
}

pub(crate) fn trade_id(event: &MatchEvent) -> u64 {
    event
        .event_id
        .log_index
        .saturating_mul(1_000)
        .saturating_add(u64::from(event.event_id.ordinal))
}

/// Exact 24h-ish ticker from the recent event window plus the live book.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Ticker {
    pub last: Fixed,
    pub open: Fixed,
    pub high: Fixed,
    pub low: Fixed,
    pub volume: Fixed,
    pub amount: Fixed,
    pub trades: u64,
    pub first_trade_id: u64,
    pub last_trade_id: u64,
    pub bid: Fixed,
    pub ask: Fixed,
}

pub(crate) fn ticker_from(
    events: &[MatchEvent],
    depth: &EngineDepth,
    last: Option<Fixed>,
) -> Ticker {
    let fills = fills(events);
    let mut ticker = Ticker {
        last: last.unwrap_or(Fixed::ZERO),
        bid: depth.bids.first().map_or(Fixed::ZERO, |level| level.price),
        ask: depth.asks.first().map_or(Fixed::ZERO, |level| level.price),
        ..Ticker::default()
    };
    if let Some(first) = fills.first() {
        ticker.open = first.price;
        ticker.first_trade_id = trade_id(first);
    }
    if let Some(last) = fills.last() {
        ticker.last_trade_id = trade_id(last);
    }
    for fill in &fills {
        ticker.high = if ticker.high == Fixed::ZERO {
            fill.price
        } else {
            ticker.high.max(fill.price)
        };
        ticker.low = if ticker.low == Fixed::ZERO {
            fill.price
        } else {
            ticker.low.min(fill.price)
        };
        ticker.volume += fill.volume;
        ticker.amount += fill.quote_volume;
        ticker.trades += 1;
    }
    if ticker.last == Fixed::ZERO {
        ticker.last = ticker.open;
    }
    ticker
}

pub(crate) fn price_scale(tick: Fixed) -> u32 {
    let text = tick.to_string();
    text.split_once('.')
        .map_or(0, |(_, fraction)| fraction.len() as u32)
}

pub(crate) fn quantity_scale(step: Fixed) -> u32 {
    price_scale(step)
}

/// A single position's projected values for the Binance API.
pub(crate) struct PositionProjection {
    pub mark: Fixed,
    pub unrealized: Fixed,
    pub mark_value: Fixed,
    pub margin_value: Fixed,
}

pub(crate) fn project_position(view: &OptionPositionView, multiplier: Fixed) -> PositionProjection {
    let size = view.position.size;
    let mark = view
        .mark
        .map_or(view.position.entry_price, |mark| mark.mark);
    let unrealized = (mark - view.position.entry_price) * size * multiplier;
    PositionProjection {
        mark,
        unrealized,
        mark_value: mark * size * multiplier,
        margin_value: view.position.margin,
    }
}

pub(crate) fn account_risk_or_zero(risk: Option<OptionAccountRisk>) -> OptionAccountRisk {
    risk.unwrap_or(OptionAccountRisk {
        user: 0,
        underlying_id: 0,
        cash: Fixed::ZERO,
        margin_equity: Fixed::ZERO,
        initial_margin: Fixed::ZERO,
        maintenance_margin: Fixed::ZERO,
        free_margin: Fixed::ZERO,
        health: Fixed::ZERO,
        close_only: false,
        liquidation_health: Fixed::ZERO,
        risk_ts_ms: 0,
        risk_max_age_ms: 0,
        risk_epoch: 0,
        seq: 0,
    })
}

pub(crate) fn map_time_in_force(tif: TimeInForce) -> &'static str {
    match tif {
        TimeInForce::Gtc => "GTC",
        TimeInForce::Ioc => "IOC",
        TimeInForce::Fok => "FOK",
        TimeInForce::Gtd(_) => "GTD",
        TimeInForce::Day => "GTC",
    }
}

/// The BFF keeps the last `clientOrderId` per ledger order so a response can
/// echo it. The ledger stores only the deterministic key, and this map is
/// deliberately best-effort (bounded, process-local).
#[derive(Default)]
pub struct ClientOrderIds {
    map: std::sync::Mutex<HashMap<u128, String>>,
}

impl ClientOrderIds {
    pub fn remember(&self, order_id: u128, client_order_id: &str) {
        if client_order_id.is_empty() {
            return;
        }
        let mut map = self.map.lock().expect("client order id map");
        if map.len() >= 16_384 {
            map.clear();
        }
        map.insert(order_id, client_order_id.to_string());
    }

    pub fn get(&self, order_id: u128) -> Option<String> {
        self.map
            .lock()
            .expect("client order id map")
            .get(&order_id)
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use matchengine_options_ledger::types::ContractStatus;

    fn level(price: i128, volume: i128) -> DepthLevel {
        DepthLevel {
            price: Fixed::from_units(price),
            volume: Fixed::from_units(volume),
            orders: 1,
        }
    }

    fn fill(log_index: u64, price: i128, volume: i128) -> MatchEvent {
        MatchEvent {
            event_id: EventId {
                log_index,
                ordinal: 0,
            },
            kind: MatchEventKind::Fill,
            order_sequence: log_index,
            side: matchengine_raft::order_book::OrderSide::Buy,
            counterparty_sequence: Some(1),
            previous_sequence: None,
            price: Fixed::from_units(price),
            volume: Fixed::from_units(volume),
            quote_volume: Fixed::from_units(price * volume),
            volume_unit: matchengine_raft::order_book::VolumeUnit::Base,
            taker_fee_asset: None,
            maker_fee_asset: None,
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
            error: Default::default(),
            reason: None,
        }
    }

    #[test]
    fn ticker_aggregates_the_recent_tape_and_live_book() {
        let events = vec![fill(1, 10, 2), fill(2, 12, 1), fill(3, 9, 3)];
        let depth = EngineDepth {
            bids: vec![level(8, 5)],
            asks: vec![level(11, 4)],
        };
        let ticker = ticker_from(&events, &depth, Some(Fixed::from_units(10)));
        assert_eq!(Fixed::from_units(10), ticker.last);
        assert_eq!(Fixed::from_units(10), ticker.open);
        assert_eq!(Fixed::from_units(12), ticker.high);
        assert_eq!(Fixed::from_units(9), ticker.low);
        assert_eq!(Fixed::from_units(6), ticker.volume);
        assert_eq!(Fixed::from_units(59), ticker.amount);
        assert_eq!(3, ticker.trades);
        assert_eq!(Fixed::from_units(8), ticker.bid);
        assert_eq!(Fixed::from_units(11), ticker.ask);
    }

    #[test]
    fn position_projection_uses_the_contract_multiplier() {
        let view = OptionPositionView {
            position: matchengine_options_ledger::types::OptionPosition {
                user: 7,
                contract: 1,
                size: Fixed::from_units(-2),
                entry_price: Fixed::from_units(10),
                margin: Fixed::from_units(500),
                realized_pnl: Fixed::ZERO,
                im_per_contract: Fixed::from_units(500),
                mm_per_contract: Fixed::from_units(300),
                risk_epoch: 1,
                margin_mode: matchengine_options_ledger::types::MarginMode::Standard,
                requested_leverage: 5,
                state: matchengine_options_ledger::types::OptionPositionState::Open,
                opened_seq: 1,
                updated_seq: 1,
            },
            mark: Some(matchengine_options_ledger::types::OptionMark {
                contract: 1,
                mark: Fixed::from_units(12),
                iv: Fixed::from_units(1) / Fixed::from_units(4),
                stress_im_per_contract: Fixed::from_units(500),
                stress_mm_per_contract: Fixed::from_units(300),
            }),
            contract: spec(),
        };
        let projected = project_position(&view, Fixed::from_units(100));
        assert_eq!(Fixed::from_units(12), projected.mark);
        assert_eq!(Fixed::from_units(-400), projected.unrealized);
        assert_eq!(Fixed::from_units(-2_400), projected.mark_value);
        assert_eq!(Fixed::from_units(500), projected.margin_value);
    }

    fn spec() -> OptionContractSpec {
        OptionContractSpec {
            contract_id: 1,
            target: 1,
            symbol_id: 1,
            underlying_id: 1,
            contract_multiplier: Fixed::from_units(100),
            quote_asset: 2,
            settlement_asset: 2,
            premium_asset: 2,
            expiry_ts: 1_798_156_800_000,
            last_trade_ts: 1_798_070_400_000,
            settlement_ts: 1_798_243_200_000,
            strike: Fixed::from_units(500),
            right: OptionRight::Call,
            exercise_style: Default::default(),
            settlement_style: Default::default(),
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
            margin_tiers: Vec::new(),
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            exercise_fee_rate: Fixed::ZERO,
            settlement_fee_rate: Fixed::ZERO,
            insurance_pool: 1,
        }
    }

    #[test]
    fn client_order_ids_are_bounded_and_echoed() {
        let ids = ClientOrderIds::default();
        ids.remember(7, "client-7");
        assert_eq!(Some("client-7".to_string()), ids.get(7));
        assert_eq!(None, ids.get(8));
    }
}
