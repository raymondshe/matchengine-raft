//! Borrowed Binance-style spot REST shape for the order BFF.
//!
//! We do not call Binance, use Binance credentials, or depend on a Binance
//! client: this module only reuses the public parameter and response
//! conventions of `/api/v3/*` and maps them onto the local ledger/engine path.
//!
//! The BFF is unsigned: `X-MBX-APIKEY`, `timestamp`, `recvWindow` and
//! `signature` are accepted but not checked. The account is selected with the
//! extension parameter `userId` (default 0). All mutations go through the same
//! ledger-only path as `/api/v1/*`.

#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use actix_web::HttpResponse;
use actix_web::delete;
use actix_web::get;
use actix_web::http::StatusCode;
use actix_web::post;
use actix_web::web;
use serde::Deserialize;
use serde::Serialize;

use matchengine_raft::match_result::EventId;
use matchengine_raft::match_result::MatchEvent;
use matchengine_raft::match_result::MatchEventKind;
use matchengine_raft::order_book::AssetClass;
use matchengine_raft::order_book::FeeAsset;
use matchengine_raft::order_book::FeeAssetPolicy;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::order_book::OrderType;
use matchengine_raft::order_book::SymbolConfig;
use matchengine_raft::order_book::TimeInForce;
use matchengine_raft::order_book::VolumeUnit;

use crate::history_projection::OrderQuery;
use crate::history_projection::ProjectedOrderRow;
use crate::state::ApiError;
use crate::state::CancelTicket;
use crate::state::DemoApp;
use crate::state::PlaceOutcome;
use crate::state::PlaceTicket;

const ORDER_LIST_ID: i64 = -1;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaceParams {
    pub symbol: String,
    pub side: String,
    #[serde(rename = "type")]
    pub order_type: String,
    #[serde(default)]
    pub time_in_force: Option<String>,
    #[serde(default)]
    pub quantity: Option<String>,
    #[serde(default)]
    pub quote_order_qty: Option<String>,
    #[serde(default)]
    pub price: Option<String>,
    #[serde(default)]
    pub stop_price: Option<String>,
    #[serde(default)]
    pub reduce_only: Option<bool>,
    #[serde(default)]
    pub iceberg_qty: Option<String>,
    #[serde(default)]
    pub new_client_order_id: Option<String>,
    #[serde(default)]
    pub new_order_resp_type: Option<String>,
    #[serde(default)]
    pub wait_ms: Option<u64>,
    #[serde(default)]
    pub good_till_date: Option<u64>,
    #[serde(default)]
    pub user_id: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelReplaceParams {
    pub symbol: String,
    pub side: String,
    #[serde(rename = "type")]
    pub order_type: String,
    #[serde(default)]
    pub time_in_force: Option<String>,
    #[serde(default)]
    pub quantity: Option<String>,
    #[serde(default)]
    pub quote_order_qty: Option<String>,
    #[serde(default)]
    pub price: Option<String>,
    #[serde(default)]
    pub new_client_order_id: Option<String>,
    #[serde(default)]
    pub new_order_resp_type: Option<String>,
    #[serde(default)]
    pub cancel_replace_mode: Option<String>,
    #[serde(default)]
    pub cancel_order_id: Option<u64>,
    #[serde(default)]
    pub orig_client_order_id: Option<String>,
    #[serde(default)]
    pub cancel_new_client_order_id: Option<String>,
    #[serde(default)]
    pub wait_ms: Option<u64>,
    #[serde(default)]
    pub user_id: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelParams {
    pub symbol: String,
    #[serde(default)]
    pub order_id: Option<u64>,
    #[serde(default)]
    pub orig_client_order_id: Option<String>,
    #[serde(default)]
    pub new_client_order_id: Option<String>,
    #[serde(default)]
    pub wait_ms: Option<u64>,
    #[serde(default)]
    pub user_id: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryOrderParams {
    pub symbol: String,
    #[serde(default)]
    pub order_id: Option<u64>,
    #[serde(default)]
    pub orig_client_order_id: Option<String>,
    #[serde(default)]
    pub user_id: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenOrdersParams {
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default)]
    pub user_id: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelAllOrdersParams {
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default)]
    pub user_id: Option<u64>,
    #[serde(default)]
    pub side: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountParams {
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default)]
    pub user_id: Option<u64>,
}

#[derive(Debug)]
pub struct ExchangeError {
    pub status: StatusCode,
    pub code: i64,
    pub msg: String,
    pub kind: String,
    pub data: Option<serde_json::Value>,
}

impl ExchangeError {
    fn new(status: u16, code: i64, msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            code,
            msg: msg.into(),
            kind: crate::error::binance_kind_for_code(code).to_string(),
            data: None,
        }
    }

    fn response(self) -> HttpResponse {
        let mut envelope =
            crate::error::ErrorEnvelope::new(self.status, self.code, self.msg, self.kind);
        envelope.data = self.data;
        envelope.response()
    }
}

impl From<ApiError> for ExchangeError {
    fn from(error: ApiError) -> Self {
        let effective_kind = if error.kind == "ledger_rejected" {
            error.message.clone()
        } else {
            error.kind.to_string()
        };
        let message = error.message.clone();
        let code = crate::error::binance_code_for_api(&error);
        let (status, msg) = match effective_kind.as_str() {
            "insufficient_funds" | "insufficient_hold" => (
                400,
                "Account has insufficient balance for requested action.".to_string(),
            ),
            "target_closed" => (400, "Market is closed.".to_string()),
            "duplicate_client_key" => (
                409,
                "Duplicate client order id for different order parameters.".to_string(),
            ),
            "order_already_exists" | "hold_already_exists" => {
                (409, "Duplicate order id.".to_string())
            }
            "order_not_found" | "hold_not_found" => (400, "Unknown order sent.".to_string()),
            "not_order_owner" => (400, "Order does not belong to this account.".to_string()),
            "invalid_symbol" | "not_configured" => (400, "Invalid symbol.".to_string()),
            "admission" => (429, "Too many requests.".to_string()),
            "unavailable" | "transport" => (
                503,
                "Internal error; unable to process your request. Please try again.".to_string(),
            ),
            "timeout" => (
                504,
                "Timeout waiting for response from backend server. Send status unknown; execution status unknown.".to_string(),
            ),
            "perp_read_budget" | "delivery_read_budget" => (429, message),
            "perp_mark_stale"
            | "perp_mark_unhealthy"
            | "perp_mark_unavailable"
            | "delivery_mark_stale"
            | "delivery_mark_unhealthy"
            | "delivery_mark_unavailable" => (503, message),
            "perp_ledger_error" | "delivery_ledger_error" | "delivery_ledger_unavailable" => {
                (503, message)
            }
            "perp_price_band" | "delivery_price_band" => (400, message),
            "perp_target_mismatch"
            | "perp_instrument_missing"
            | "delivery_target_mismatch"
            | "delivery_contract_missing"
            | "unknown_instrument"
            | "ledger_not_enabled"
            | "perp_order_not_found"
            | "delivery_order_not_found"
            | "delivery_unknown_contract"
            | "delivery_contract_not_trading" => (error.status.as_u16(), message),
            "perp_conflict" | "delivery_conflict" | "delivery_amend_pending" => {
                (409, message)
            }
            "insufficient_collateral" | "options_insufficient_collateral" => (400, message),
            "bridge_not_backed" => (503, message),
            "bad_request" => (400, message),
            "conflict" => (409, message),
            "decode" => (502, message),
            _ => {
                let status = if error.status.is_success() {
                    500
                } else {
                    error.status.as_u16()
                };
                (status, message)
            }
        };
        let mut out = Self::new(status, code, msg);
        out.kind = effective_kind;
        out
    }
}

/// The borrowed error bodies normally have no `data`; the field is kept
/// optional for the pending-intent extension.

#[derive(Serialize)]
pub(crate) struct ExchangeOrder {
    symbol: String,
    #[serde(rename = "orderId")]
    order_id: u64,
    #[serde(rename = "orderListId")]
    order_list_id: i64,
    #[serde(rename = "clientOrderId")]
    client_order_id: String,
    #[serde(rename = "origClientOrderId", skip_serializing_if = "Option::is_none")]
    orig_client_order_id: Option<String>,
    #[serde(rename = "transactTime")]
    transact_time: u64,
    price: Fixed,
    #[serde(rename = "origQty")]
    orig_qty: Fixed,
    #[serde(rename = "executedQty")]
    executed_qty: Fixed,
    #[serde(rename = "cummulativeQuoteQty")]
    cummulative_quote_qty: Fixed,
    status: String,
    #[serde(rename = "timeInForce")]
    time_in_force: String,
    #[serde(rename = "type")]
    order_type: String,
    side: String,
    #[serde(rename = "stopPrice")]
    stop_price: Fixed,
    #[serde(rename = "icebergQty")]
    iceberg_qty: Fixed,
    time: u64,
    #[serde(rename = "updateTime")]
    update_time: u64,
    #[serde(rename = "isWorking")]
    is_working: bool,
    #[serde(rename = "workingTime")]
    working_time: u64,
    #[serde(rename = "selfTradePreventionMode")]
    self_trade_prevention_mode: String,
    #[serde(rename = "origQuoteOrderQty")]
    orig_quote_order_qty: Fixed,
    #[serde(skip_serializing_if = "Option::is_none")]
    fills: Option<Vec<ExchangeFill>>,
    /// Durable BFF intent id for ledger-mode orders.
    #[serde(rename = "intentId", skip_serializing_if = "Option::is_none")]
    intent_id: Option<String>,
    /// Additive user-scoped desk metadata (freeze economics, leverage,
    /// parked-stop flag) for the trading terminal. Never carries engine/node
    /// or target-catalog internals.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) desk: Option<crate::state::DeskOrderProjection>,
    /// True when the bounded wait elapsed with the intent still unresolved;
    /// the route returns 202 and the status is PENDING_NEW, never REJECTED.
    #[serde(skip)]
    pending: bool,
}

#[cfg(test)]
impl ExchangeOrder {
    pub(crate) fn symbol(&self) -> &str {
        &self.symbol
    }

    pub(crate) fn order_id(&self) -> u64 {
        self.order_id
    }

    pub(crate) fn client_order_id(&self) -> &str {
        &self.client_order_id
    }

    pub(crate) fn status(&self) -> &str {
        &self.status
    }

    pub(crate) fn pending(&self) -> bool {
        self.pending
    }
}

#[derive(Serialize)]
struct ExchangeFill {
    price: Fixed,
    qty: Fixed,
    commission: Fixed,
    #[serde(rename = "commissionAsset")]
    commission_asset: String,
    #[serde(rename = "tradeId")]
    trade_id: u64,
}

#[derive(Serialize)]
struct ExchangeBalance {
    asset: String,
    free: Fixed,
    locked: Fixed,
}

#[derive(Serialize)]
pub(crate) struct ExchangeAccount {
    #[serde(rename = "makerCommission")]
    maker_commission: u64,
    #[serde(rename = "takerCommission")]
    taker_commission: u64,
    #[serde(rename = "buyerCommission")]
    buyer_commission: u64,
    #[serde(rename = "sellerCommission")]
    seller_commission: u64,
    #[serde(rename = "canTrade")]
    can_trade: bool,
    #[serde(rename = "canWithdraw")]
    can_withdraw: bool,
    #[serde(rename = "canDeposit")]
    can_deposit: bool,
    #[serde(rename = "updateTime")]
    update_time: u64,
    #[serde(rename = "accountType")]
    account_type: String,
    balances: Vec<ExchangeBalance>,
    permissions: Vec<String>,
}

#[derive(Serialize)]
pub(crate) struct ExchangeInfo {
    timezone: String,
    #[serde(rename = "serverTime")]
    server_time: u64,
    #[serde(rename = "rateLimits")]
    rate_limits: Vec<serde_json::Value>,
    #[serde(rename = "exchangeFilters")]
    exchange_filters: Vec<serde_json::Value>,
    symbols: Vec<ExchangeSymbol>,
}

#[derive(Serialize)]
struct ExchangeSymbol {
    symbol: String,
    status: String,
    #[serde(rename = "baseAsset")]
    base_asset: String,
    #[serde(rename = "baseAssetPrecision")]
    base_asset_precision: u8,
    #[serde(rename = "quoteAsset")]
    quote_asset: String,
    #[serde(rename = "quotePrecision")]
    quote_precision: u8,
    #[serde(rename = "quoteAssetPrecision")]
    quote_asset_precision: u8,
    #[serde(rename = "baseCommissionPrecision")]
    base_commission_precision: u8,
    #[serde(rename = "quoteCommissionPrecision")]
    quote_commission_precision: u8,
    #[serde(rename = "orderTypes")]
    order_types: Vec<String>,
    #[serde(rename = "icebergAllowed")]
    iceberg_allowed: bool,
    #[serde(rename = "ocoAllowed")]
    oco_allowed: bool,
    #[serde(rename = "otoAllowed")]
    oto_allowed: bool,
    #[serde(rename = "quoteOrderQtyMarketAllowed")]
    quote_order_qty_market_allowed: bool,
    #[serde(rename = "allowTrailingStop")]
    allow_trailing_stop: bool,
    #[serde(rename = "cancelReplaceAllowed")]
    cancel_replace_allowed: bool,
    #[serde(rename = "isSpotTradingAllowed")]
    is_spot_trading_allowed: bool,
    #[serde(rename = "isMarginTradingAllowed")]
    is_margin_trading_allowed: bool,
    filters: Vec<serde_json::Value>,
    permissions: Vec<String>,
    #[serde(rename = "defaultSelfTradePreventionMode")]
    default_self_trade_prevention_mode: String,
    #[serde(rename = "priceDecimals", skip_serializing_if = "Option::is_none")]
    price_decimals: Option<u8>,
    #[serde(rename = "priceTick", skip_serializing_if = "Option::is_none")]
    price_tick: Option<String>,
    #[serde(rename = "quantityDecimals", skip_serializing_if = "Option::is_none")]
    quantity_decimals: Option<u8>,
    #[serde(rename = "quantityStep", skip_serializing_if = "Option::is_none")]
    quantity_step: Option<String>,
    #[serde(rename = "quoteDecimals", skip_serializing_if = "Option::is_none")]
    quote_decimals: Option<u8>,
    #[serde(rename = "marketHours", skip_serializing_if = "Option::is_none")]
    market_hours: Option<crate::market_hours::MarketHoursView>,
    #[serde(rename = "symbolId", skip_serializing_if = "Option::is_none")]
    symbol_id: Option<u32>,
    #[serde(rename = "baseAssetClass", skip_serializing_if = "Option::is_none")]
    base_asset_class: Option<String>,
    #[serde(rename = "quoteAssetClass", skip_serializing_if = "Option::is_none")]
    quote_asset_class: Option<String>,
    #[serde(rename = "feeAssetPolicy", skip_serializing_if = "Option::is_none")]
    fee_asset_policy: Option<String>,
    /// Explicit canonical trading status (#63h).
    #[serde(rename = "tradingStatus")]
    trading_status: String,
    #[serde(rename = "expiryDate")]
    expiry_date: Option<u64>,
    #[serde(rename = "lastTradeTs")]
    last_trade_ts: Option<u64>,
    #[serde(rename = "settlementTs")]
    settlement_ts: Option<u64>,
    #[serde(rename = "cutoffTime")]
    cutoff_time: Option<u64>,
    #[serde(rename = "stepSize", skip_serializing_if = "Option::is_none")]
    step_size: Option<String>,
    #[serde(rename = "multiplier", skip_serializing_if = "Option::is_none")]
    multiplier: Option<String>,
    /// BFF target id; the terminal uses it instead of the uppercase Binance
    /// symbol so the ledger routes keep their lowercase
    /// ids (`gbpusd`).
    #[serde(rename = "targetId")]
    target_id: String,
    label: String,
    /// LiveContract phase; the Binance `status` above stays the coarse
    /// exchange label.
    phase: String,
    #[serde(rename = "chainRevision")]
    chain_revision: u64,
    group: String,
    #[serde(rename = "marketData")]
    market_data: bool,
    #[serde(rename = "marketDataSymbol")]
    market_data_symbol: String,
    ledger: bool,
}

fn rate_key(request: &actix_web::HttpRequest, user: Option<u64>) -> String {
    let api_key = request
        .headers()
        .get("X-MBX-APIKEY")
        .and_then(|value| value.to_str().ok());
    crate::rate_limit::request_key(api_key, None, user)
}

async fn rate_charge(
    app: &DemoApp,
    request: &actix_web::HttpRequest,
    user: Option<u64>,
    weight: u64,
    orders: u64,
) -> Result<crate::rate_limit::RateUsage, HttpResponse> {
    app.rate_limiter()
        .charge(&rate_key(request, user), weight, orders)
        .await
        .map_err(|error| error.into_response())
}

fn finish_rate(usage: crate::rate_limit::RateUsage, mut response: HttpResponse) -> HttpResponse {
    usage.apply_headers(&mut response);
    response
}

#[post("/api/v3/order")]
pub async fn place_order(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    form: web::Form<PlaceParams>,
) -> HttpResponse {
    let params = form.into_inner();
    let usage = match rate_charge(&app, &request, params.user_id, 1, 1).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match place_inner(&app, params).await {
        Ok(order) => {
            if order.pending {
                HttpResponse::Accepted()
                    .insert_header(("Retry-After", "1"))
                    .insert_header((
                        "Location",
                        format!(
                            "/api/v3/order?symbol={}&intentId={}",
                            order.symbol,
                            order.intent_id.clone().unwrap_or_default()
                        ),
                    ))
                    .json(order)
            } else {
                HttpResponse::Ok().json(order)
            }
        }
        Err(error) => error.response(),
    };
    finish_rate(usage, response)
}

#[post("/api/v3/order/cancelReplace")]
pub async fn cancel_replace(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    form: web::Form<CancelReplaceParams>,
) -> HttpResponse {
    let params = form.into_inner();
    let usage = match rate_charge(&app, &request, params.user_id, 1, 1).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match cancel_replace_inner(&app, params).await {
        Ok(order) => {
            if order.pending {
                HttpResponse::Accepted()
                    .insert_header(("Retry-After", "1"))
                    .json(order)
            } else {
                HttpResponse::Ok().json(order)
            }
        }
        Err(error) => error.response(),
    };
    finish_rate(usage, response)
}

#[post("/fapi/v1/order")]
pub async fn perp_place_order(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    form: web::Form<PlaceParams>,
) -> HttpResponse {
    let params = form.into_inner();
    let usage = match rate_charge(&app, &request, params.user_id, 1, 1).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match perp_place_inner(&app, params).await {
        Ok(order) => {
            if order.pending {
                HttpResponse::Accepted()
                    .insert_header(("Retry-After", "1"))
                    .insert_header((
                        "Location",
                        format!(
                            "/fapi/v1/order?symbol={}&intentId={}",
                            order.symbol,
                            order.intent_id.clone().unwrap_or_default()
                        ),
                    ))
                    .json(order)
            } else {
                HttpResponse::Ok().json(order)
            }
        }
        Err(error) => error.response(),
    };
    finish_rate(usage, response)
}

#[delete("/api/v3/order")]
pub async fn cancel_order(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    query: web::Query<CancelParams>,
) -> HttpResponse {
    let params = query.into_inner();
    let usage = match rate_charge(&app, &request, params.user_id, 1, 1).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match cancel_inner(&app, params).await {
        Ok(order) => {
            if order.status == "PENDING_CANCEL" {
                HttpResponse::Accepted()
                    .insert_header(("Retry-After", "1"))
                    .json(order)
            } else {
                HttpResponse::Ok().json(order)
            }
        }
        Err(error) => error.response(),
    };
    finish_rate(usage, response)
}

#[delete("/fapi/v1/order")]
pub async fn perp_cancel_order(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    query: web::Query<CancelParams>,
) -> HttpResponse {
    let params = query.into_inner();
    let usage = match rate_charge(&app, &request, params.user_id, 1, 1).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match perp_cancel_inner(&app, params).await {
        Ok(order) => {
            if order.status == "PENDING_CANCEL" {
                HttpResponse::Accepted()
                    .insert_header(("Retry-After", "1"))
                    .json(order)
            } else {
                HttpResponse::Ok().json(order)
            }
        }
        Err(error) => error.response(),
    };
    finish_rate(usage, response)
}

#[get("/api/v3/order")]
pub async fn query_order(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    query: web::Query<QueryOrderParams>,
) -> HttpResponse {
    let params = query.into_inner();
    let usage = match rate_charge(&app, &request, params.user_id, 2, 0).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match query_order_inner(&app, params).await {
        Ok(order) => HttpResponse::Ok().json(order),
        Err(error) => error.response(),
    };
    finish_rate(usage, response)
}

#[get("/fapi/v1/order")]
pub async fn perp_query_order(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    query: web::Query<QueryOrderParams>,
) -> HttpResponse {
    let params = query.into_inner();
    let usage = match rate_charge(&app, &request, params.user_id, 1, 0).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match perp_query_order_inner(&app, params).await {
        Ok(order) => HttpResponse::Ok().json(order),
        Err(error) => error.response(),
    };
    finish_rate(usage, response)
}

#[get("/api/v3/openOrders")]
pub async fn open_orders(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    query: web::Query<OpenOrdersParams>,
) -> HttpResponse {
    open_orders_response(&app, &request, query.into_inner(), false).await
}

#[get("/fapi/v1/openOrders")]
pub async fn perp_open_orders(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    query: web::Query<OpenOrdersParams>,
) -> HttpResponse {
    open_orders_response(&app, &request, query.into_inner(), true).await
}

async fn open_orders_response(
    app: &DemoApp,
    request: &actix_web::HttpRequest,
    params: OpenOrdersParams,
    derivative: bool,
) -> HttpResponse {
    let weight = if params
        .symbol
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
    {
        3
    } else {
        40
    };
    let usage = match rate_charge(app, request, params.user_id, weight, 0).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match open_orders_inner_for(app, params, derivative).await {
        Ok((orders, version)) => {
            let mut response = HttpResponse::Ok();
            if let Some(version) = version {
                response.insert_header((
                    "X-Desk-State-Version",
                    format!("{}:{}", version.log_index, version.ordinal),
                ));
            }
            response.json(orders)
        }
        Err(error) => error.response(),
    };
    finish_rate(usage, response)
}

#[actix_web::delete("/api/v3/openOrders")]
pub async fn cancel_open_orders(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    query: web::Query<CancelAllOrdersParams>,
) -> HttpResponse {
    let params = query.into_inner();
    let usage = match rate_charge(&app, &request, params.user_id, 1, 1).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match cancel_open_orders_inner(&app, params).await {
        Ok(result) => HttpResponse::Ok().json(result),
        Err(error) => error.response(),
    };
    finish_rate(usage, response)
}

#[actix_web::delete("/fapi/v1/allOpenOrders")]
pub async fn perp_all_open_orders(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    query: web::Query<CancelAllOrdersParams>,
) -> HttpResponse {
    let params = query.into_inner();
    let usage = match rate_charge(&app, &request, params.user_id, 1, 1).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match perp_cancel_open_orders_inner(&app, params).await {
        Ok(result) => HttpResponse::Ok().json(result),
        Err(error) => error.response(),
    };
    finish_rate(usage, response)
}

#[get("/api/v3/account")]
pub async fn account(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    query: web::Query<AccountParams>,
) -> HttpResponse {
    let params = query.into_inner();
    let usage = match rate_charge(&app, &request, params.user_id, 10, 0).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match account_inner(&app, params).await {
        Ok(account) => HttpResponse::Ok().json(account),
        Err(error) => error.response(),
    };
    finish_rate(usage, response)
}

#[get("/fapi/v1/positionRisk")]
pub async fn perp_position_risk(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    query: web::Query<AccountParams>,
) -> HttpResponse {
    let params = query.into_inner();
    let usage = match rate_charge(&app, &request, params.user_id, 5, 0).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match perp_position_risk_inner(&app, params).await {
        Ok(rows) => HttpResponse::Ok().json(rows),
        Err(error) => error.response(),
    };
    finish_rate(usage, response)
}

pub(crate) async fn perp_position_risk_inner(
    app: &DemoApp,
    params: AccountParams,
) -> Result<serde_json::Value, ExchangeError> {
    let symbol = params
        .symbol
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            ExchangeError::new(
                400,
                -1102,
                "Mandatory parameter 'symbol' was not sent, was empty/null, or malformed.",
            )
        })?;
    let backend = perp_backend_by_symbol(app, symbol)?;
    let perp = backend.perp().ok_or_else(|| {
        ExchangeError::new(400, -1100, "positionRisk requires a perpetual target")
    })?;
    let config = backend.symbol_config().await?;
    let quote = matchengine_ledger::types::asset_id(&config.quote_asset.code);
    let view = perp
        .user_state_now(params.user_id.unwrap_or(0), quote)
        .await?;
    Ok(crate::exchange_api::position_risk_rows(
        &symbol_name(&backend.id),
        &config.quote_asset.code,
        &view,
    ))
}

/// Pure projection so the risk fields can be unit-tested without a live
/// ledger; the HTTP handler supplies one coherent user-state view.
pub(crate) fn position_risk_rows(
    symbol: &str,
    margin_asset: &str,
    view: &matchengine_perp_ledger::types::UserStateView,
) -> serde_json::Value {
    let mark = view
        .mark
        .map(|point| point.mark)
        .or_else(|| view.account_risk.map(|risk| risk.mark))
        .unwrap_or(Fixed::ZERO);
    let risk = view.account_risk;
    let rows: Vec<serde_json::Value> = view
        .positions
        .iter()
        .filter(|row| row.position.size != Fixed::ZERO)
        .map(|row| {
            let position = row.position;
            let row_risk = risk.filter(|risk| risk.instrument == position.instrument);
            let unrealized = row_risk.map_or((mark - position.entry_price) * position.size, |risk| {
                risk.unrealized_pnl
            });
            let mut value = serde_json::json!({
                "symbol": symbol,
                "positionSide": "BOTH",
                "positionAmt": position.size,
                "entryPrice": position.entry_price,
                "breakEvenPrice": position.entry_price,
                "markPrice": mark,
                "unRealizedProfit": unrealized,
                "liquidationPrice": row_risk.map_or(position.liquidation_price, |risk| risk.liquidation_price),
                "isolatedWallet": position.margin,
                "notional": mark * position.size,
                "isolatedMargin": position.margin,
                "marginAsset": margin_asset,
                "updateTime": crate::options_flow::now_ms(),
            });
            if let Some(risk) = row_risk {
                value["maintenanceMargin"] = serde_json::json!(risk.maintenance_margin);
                value["equity"] = serde_json::json!(risk.equity);
                value["health"] = serde_json::json!(risk.health);
                value["adlRank"] = serde_json::json!(risk.adl_rank);
            }
            value
        })
        .collect();
    serde_json::Value::Array(rows)
}

#[get("/api/v3/exchangeInfo")]
pub async fn exchange_info(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
) -> HttpResponse {
    let usage = match rate_charge(&app, &request, None, 10, 0).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match exchange_info_inner(&app).await {
        Ok(info) => HttpResponse::Ok().json(info),
        Err(error) => error.response(),
    };
    finish_rate(usage, response)
}

/// Binance USDⓈ-M futures discovery. The lab BFF serves the public subset the
/// terminal needs (symbols, contract type, status, filters and the BFF target
/// extensions).
#[get("/fapi/v1/exchangeInfo")]
pub async fn perp_exchange_info(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
) -> HttpResponse {
    let usage = match rate_charge(&app, &request, None, 1, 0).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match perp_exchange_info_inner(&app).await {
        Ok(info) => HttpResponse::Ok().json(info),
        Err(error) => error.response(),
    };
    finish_rate(usage, response)
}

fn fixed_decimal_places(value: Fixed) -> u8 {
    value
        .to_string()
        .split_once('.')
        .map_or(0, |(_, fraction)| fraction.len() as u8)
}

pub(crate) async fn perp_exchange_info_inner(
    app: &DemoApp,
) -> Result<serde_json::Value, ExchangeError> {
    app.trigger_phase_refresh();
    let mut symbols = Vec::new();
    for backend in app.targets() {
        if backend.product != crate::freeze::Product::Perpetual {
            continue;
        }
        let config = backend.symbol_config().await?;
        let info = backend.info_resolved().await;
        let price_decimals = info.price_decimals.unwrap_or(config.price_decimals);
        let quantity_decimals = info
            .quantity_decimals
            .unwrap_or_else(|| fixed_decimal_places(config.base_lot));
        let price_tick = info
            .price_tick
            .clone()
            .unwrap_or_else(|| config.price_tick.to_string());
        let quantity_step = info
            .quantity_step
            .clone()
            .unwrap_or_else(|| config.base_lot.to_string());
        let quote_decimals = info.quote_decimals.unwrap_or(config.quote_asset.decimals);
        let phase = info.phase.trim().to_ascii_lowercase();
        let trading = phase.is_empty()
            || matches!(
                phase.as_str(),
                "trading" | "listed" | "ready" | "feed_pending"
            );
        symbols.push(serde_json::json!({
            "symbol": info.symbol,
            "pair": format!("{}{}", config.base_asset.code, config.quote_asset.code),
            "contractType": "PERPETUAL",
            "status": if trading { "TRADING" } else { "BREAK" },
            "baseAsset": config.base_asset.code,
            "quoteAsset": config.quote_asset.code,
            "marginAsset": config.quote_asset.code,
            "pricePrecision": price_decimals,
            "quantityPrecision": quantity_decimals,
            "baseAssetPrecision": config.base_asset.decimals,
            "quotePrecision": config.quote_asset.decimals,
            "priceDecimals": price_decimals,
            "quantityDecimals": quantity_decimals,
            "priceTick": price_tick,
            "quantityStep": quantity_step,
            "quoteDecimals": quote_decimals,
            "symbolId": config.symbol_id,
            "baseAssetClass": asset_class_label(config.base_asset.class),
            "quoteAssetClass": asset_class_label(config.quote_asset.class),
            "feeAssetPolicy": fee_asset_policy_label(config.fee_asset_policy),
            "underlyingType": "COIN",
            "underlyingSubType": [],
            "orderTypes": [
                "LIMIT", "MARKET", "STOP", "STOP_MARKET",
                "TAKE_PROFIT", "TAKE_PROFIT_MARKET"
            ],
            "timeInForce": ["GTC", "IOC", "FOK", "GTD"],
            "filters": [
                {
                    "filterType": "PRICE_FILTER",
                    "minPrice": "0",
                    "maxPrice": "0",
                    "tickSize": price_tick,
                },
                {
                    "filterType": "LOT_SIZE",
                    "minQty": "0",
                    "maxQty": "0",
                    "stepSize": quantity_step,
                },
                {
                    "filterType": "MIN_NOTIONAL",
                    "notional": "0",
                    "applyToMarket": true,
                    "avgPriceMins": 5,
                },
            ],
            "targetId": info.target_id,
            "label": info.label,
            "phase": info.phase,
            "tradingStatus": info.trading_status,
            "expiryDate": info.expiry_date,
            "lastTradeTs": info.last_trade_ts,
            "settlementTs": info.settlement_ts,
            "cutoffTime": info.cutoff_time,
            "stepSize": quantity_step,
            "multiplier": info.multiplier,
            "chainRevision": info.chain_revision,
            "group": info.group,
            "marketData": info.market_data,
            "marketDataSymbol": info.canonical_market_data_symbol,
            "ledger": info.perp_ledger,
        }));
    }
    Ok(serde_json::json!({
        "timezone": "UTC",
        "serverTime": now_ms(),
        "rateLimits": [],
        "exchangeFilters": [],
        "symbols": symbols,
    }))
}

#[get("/api/v3/time")]
pub async fn server_time(app: web::Data<DemoApp>, request: actix_web::HttpRequest) -> HttpResponse {
    let usage = match rate_charge(&app, &request, None, 1, 0).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    finish_rate(
        usage,
        HttpResponse::Ok().json(serde_json::json!({ "serverTime": now_ms() })),
    )
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateLimitOrderParams {
    #[serde(default, alias = "user_id")]
    pub user_id: Option<u64>,
}

async fn rate_limit_order_inner(
    app: &DemoApp,
    request: &actix_web::HttpRequest,
    params: &RateLimitOrderParams,
) -> Result<(serde_json::Value, crate::rate_limit::RateUsage), HttpResponse> {
    let key = rate_key(request, params.user_id);
    let usage = app
        .rate_limiter()
        .charge(&key, 1, 0)
        .await
        .map_err(|error| error.into_response())?;
    let rows = serde_json::json!([
        {
            "rateLimitType": "ORDERS",
            "interval": "SECOND",
            "intervalNum": 10,
            "limit": usage.orders_10s_limit,
            "count": usage.orders_10s,
        },
        {
            "rateLimitType": "ORDERS",
            "interval": "MINUTE",
            "intervalNum": 1,
            "limit": usage.orders_1m_limit,
            "count": usage.orders_1m,
        }
    ]);
    Ok((rows, usage))
}

#[get("/api/v3/rateLimit/order")]
pub async fn spot_rate_limit_order(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    query: web::Query<RateLimitOrderParams>,
) -> HttpResponse {
    match rate_limit_order_inner(&app, &request, &query).await {
        Ok((rows, usage)) => finish_rate(usage, HttpResponse::Ok().json(rows)),
        Err(response) => response,
    }
}

#[get("/fapi/v1/rateLimit/order")]
pub async fn perp_rate_limit_order(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    query: web::Query<RateLimitOrderParams>,
) -> HttpResponse {
    match rate_limit_order_inner(&app, &request, &query).await {
        Ok((rows, usage)) => finish_rate(usage, HttpResponse::Ok().json(rows)),
        Err(response) => response,
    }
}

pub(crate) async fn place_inner(
    app: &DemoApp,
    params: PlaceParams,
) -> Result<ExchangeOrder, ExchangeError> {
    place_inner_with(app, params, false).await
}

pub(crate) async fn perp_place_inner(
    app: &DemoApp,
    params: PlaceParams,
) -> Result<ExchangeOrder, ExchangeError> {
    place_inner_with(app, params, true).await
}

fn resolve_exchange_backend(
    app: &DemoApp,
    symbol: &str,
    perp: bool,
) -> Result<std::sync::Arc<crate::state::EngineBackend>, ExchangeError> {
    if perp {
        perp_backend_by_symbol(app, symbol)
    } else {
        Ok(app.backend_by_symbol(symbol)?)
    }
}

async fn place_inner_with(
    app: &DemoApp,
    params: PlaceParams,
    perp: bool,
) -> Result<ExchangeOrder, ExchangeError> {
    let backend = resolve_exchange_backend(app, &params.symbol, perp)?;
    let symbol = backend.symbol_config().await?;
    let user = params.user_id.unwrap_or(0);
    let side = parse_side(&params.side)?;
    let requested = params.order_type.to_ascii_uppercase();
    let mut order_type = OrderType::Limit;
    let mut post_only = false;
    let mut stop_price = Fixed::ZERO;
    let mut price = None;
    let mut tif = params
        .time_in_force
        .as_deref()
        .unwrap_or("GTC")
        .to_ascii_uppercase();
    match requested.as_str() {
        "LIMIT" => {
            price = Some(parse_decimal(params.price.as_deref(), "price")?);
        }
        "MARKET" => {
            order_type = OrderType::Market;
            if params.price.is_some() {
                return Err(ExchangeError::new(
                    400,
                    -1100,
                    "MARKET orders do not accept a price.",
                ));
            }
            if tif.is_empty() {
                tif = "IOC".to_string();
            }
        }
        "LIMIT_MAKER" => {
            post_only = true;
            price = Some(parse_decimal(params.price.as_deref(), "price")?);
            tif = "GTC".to_string();
        }
        "STOP_LOSS" => {
            order_type = OrderType::Market;
            stop_price = parse_decimal(params.stop_price.as_deref(), "stopPrice")?;
            if stop_price <= Fixed::ZERO {
                return Err(ExchangeError::new(
                    400,
                    -1102,
                    "stopPrice must be positive.",
                ));
            }
            tif = "IOC".to_string();
        }
        "STOP_LOSS_LIMIT" => {
            stop_price = parse_decimal(params.stop_price.as_deref(), "stopPrice")?;
            if stop_price <= Fixed::ZERO {
                return Err(ExchangeError::new(
                    400,
                    -1102,
                    "stopPrice must be positive.",
                ));
            }
            price = Some(parse_decimal(params.price.as_deref(), "price")?);
        }
        "TAKE_PROFIT" | "TAKE_PROFIT_LIMIT" => {
            return Err(ExchangeError::new(
                400,
                -1100,
                "TAKE_PROFIT orders are not supported by this engine; use STOP_LOSS/STOP_LOSS_LIMIT.",
            ));
        }
        other => {
            return Err(ExchangeError::new(
                400,
                -1100,
                format!("Unsupported order type {other}."),
            ));
        }
    }
    let (volume, volume_unit) = match (
        params.quantity.as_deref(),
        params.quote_order_qty.as_deref(),
    ) {
        (Some(quantity), None) => (parse_decimal(Some(quantity), "quantity")?, VolumeUnit::Base),
        (None, Some(quote)) => (
            parse_decimal(Some(quote), "quoteOrderQty")?,
            VolumeUnit::Quote,
        ),
        (Some(_), Some(_)) => {
            return Err(ExchangeError::new(
                400,
                -1102,
                "quantity and quoteOrderQty are mutually exclusive.",
            ));
        }
        (None, None) => {
            return Err(ExchangeError::new(
                400,
                -1102,
                "Mandatory parameter 'quantity' was not sent, was empty/null, or malformed.",
            ));
        }
    };
    if volume <= Fixed::ZERO {
        return Err(ExchangeError::new(400, -1102, "quantity must be positive."));
    }
    if volume_unit == VolumeUnit::Quote && order_type != OrderType::Market {
        return Err(ExchangeError::new(
            400,
            -1102,
            "quoteOrderQty is only supported for MARKET orders.",
        ));
    }
    if perp && volume_unit != VolumeUnit::Base {
        return Err(ExchangeError::new(
            400,
            -1102,
            "quoteOrderQty is not supported for perpetual orders; send quantity in base units.",
        ));
    }
    let display_volume = params
        .iceberg_qty
        .as_deref()
        .map(|value| parse_decimal(Some(value), "icebergQty"))
        .transpose()?;
    let expiry_ms = if tif == "GTD" {
        Some(params.good_till_date.ok_or_else(|| {
            ExchangeError::new(400, -1102, "GTD requires the goodTillDate parameter.")
        })?)
    } else {
        None
    };
    let client_order_id = match params.new_client_order_id {
        Some(id) => {
            validate_client_order_id(&id)?;
            id
        }
        None => format!("web-{}-{}", now_ms(), next_client_id()),
    };
    let explicit_response_type = params.new_order_resp_type.is_some();
    let response_type = match params
        .new_order_resp_type
        .as_deref()
        .unwrap_or("RESULT")
        .to_ascii_uppercase()
        .as_str()
    {
        "ACK" => "ACK",
        "RESULT" => "RESULT",
        "FULL" => "FULL",
        other => {
            return Err(ExchangeError::new(
                400,
                -1100,
                format!("Invalid newOrderRespType {other}; expected ACK, RESULT or FULL."),
            ));
        }
    };
    // Compatibility default: an omitted newOrderRespType keeps the BFF
    // `--order-wait-ms` behavior (0 = immediate 202). An explicit RESULT/FULL
    // opts into a bounded wait (backend order_wait_ms, else 1 s).
    let backend_wait = backend
        .info()
        .order_wait_ms
        .min(crate::state::MAX_ORDER_WAIT_MS);
    let default_wait = if response_type == "ACK" {
        0
    } else if backend.info().order_wait_ms > 0 {
        backend_wait
    } else if explicit_response_type {
        1_000
    } else {
        0
    };
    let wait_ms = params
        .wait_ms
        .unwrap_or(default_wait)
        .min(crate::state::MAX_ORDER_WAIT_MS);
    let ticket = PlaceTicket {
        side,
        user_id: user,
        target: backend.id.clone(),
        leverage: None,
        order_type,
        tif: tif.clone(),
        price,
        volume,
        volume_unit,
        post_only,
        reduce_only: params.reduce_only.unwrap_or(false),
        stop_price: (stop_price > Fixed::ZERO).then_some(stop_price),
        display_volume,
        expiry_ms,
        maker_fee_rate: Fixed::ZERO,
        taker_fee_rate: Fixed::ZERO,
        client_order_id: Some(client_order_id.clone()),
        wait_ms: Some(wait_ms),
    };
    let outcome = app.place(ticket).await?;
    match outcome {
        PlaceOutcome::Accepted(result) => {
            if result.state.as_deref() == Some("rejected")
                || result.status == "REJECTED"
                || result.error.is_some()
            {
                return Err(ExchangeError::new(
                    400,
                    -2010,
                    result
                        .error
                        .unwrap_or_else(|| "Order rejected by the matching engine.".to_string()),
                ));
            }
            let sequence = result.sequence.ok_or_else(|| {
                ExchangeError::new(500, -1000, "Order accepted without an engine sequence.")
            })?;
            let mut fill_events: Vec<MatchEvent> = result
                .events
                .iter()
                .filter(|event| {
                    event.kind == MatchEventKind::Fill && event.order_sequence == sequence
                })
                .copied()
                .collect();
            if response_type == "FULL" && fill_events.is_empty() && result.events.is_empty() {
                // Ledger-only responses carry no engine events. Read the
                // retained engine window for this immediate order to populate
                // FULL fills without blocking the hot path for ACK/RESULT.
                if let Ok(events) = crate::options_api::recent_events(backend.as_ref()).await {
                    fill_events = events
                        .into_iter()
                        .filter(|event| {
                            event.kind == MatchEventKind::Fill && event.order_sequence == sequence
                        })
                        .collect();
                }
            }
            let mut executed = Fixed::ZERO;
            let mut quote = Fixed::ZERO;
            let mut fills = Vec::new();
            for event in &fill_events {
                executed = executed.saturating_add(event.volume);
                quote = quote.saturating_add(event.quote_volume);
                if response_type == "FULL" {
                    fills.push(fill_from_event(event, &symbol));
                }
            }
            if let Some(executed_qty) = result.executed_qty
                && (executed_qty > Fixed::ZERO || fill_events.is_empty())
            {
                executed = executed_qty;
            }
            if quote <= Fixed::ZERO && executed > Fixed::ZERO {
                let fill_price = result.price.or(price).unwrap_or(Fixed::ZERO);
                quote = Fixed::notional(fill_price, executed).unwrap_or(Fixed::ZERO);
            }
            let orig_qty = result
                .orig_qty
                .unwrap_or(if volume_unit == VolumeUnit::Base {
                    volume
                } else {
                    executed
                });
            let mut status = if result.status.is_empty() {
                result
                    .state
                    .as_deref()
                    .map(exchange_status_from_str)
                    .unwrap_or_else(|| "NEW".to_string())
            } else {
                result.status.clone()
            };
            // A ledger read can trail the engine event that FULL fills saw.
            // Keep the response coherent: a fill event advances the status.
            if executed > Fixed::ZERO && matches!(status.as_str(), "PENDING_NEW" | "NEW") {
                status = if orig_qty > Fixed::ZERO && executed >= orig_qty {
                    "FILLED".to_string()
                } else {
                    "PARTIALLY_FILLED".to_string()
                };
            }
            Ok(ExchangeOrder {
                symbol: symbol_name(&backend.id),
                order_id: sequence,
                order_list_id: ORDER_LIST_ID,
                client_order_id,
                orig_client_order_id: None,
                transact_time: now_ms(),
                price: result.price.or(price).unwrap_or(Fixed::ZERO),
                orig_qty,
                executed_qty: executed,
                cummulative_quote_qty: quote,
                status: status.clone(),
                time_in_force: if tif.is_empty() {
                    "GTC".to_string()
                } else {
                    tif
                },
                order_type: exchange_order_type(requested.as_str(), post_only),
                side: exchange_side(side),
                stop_price,
                iceberg_qty: display_volume.unwrap_or(Fixed::ZERO),
                time: now_ms(),
                update_time: now_ms(),
                is_working: matches!(
                    status.as_str(),
                    "NEW" | "PARTIALLY_FILLED" | "PENDING_CANCEL" | "PENDING_AMEND"
                ),
                working_time: now_ms(),
                self_trade_prevention_mode: "NONE".to_string(),
                orig_quote_order_qty: if volume_unit == VolumeUnit::Quote {
                    volume
                } else {
                    Fixed::ZERO
                },
                fills: (response_type == "FULL").then_some(fills),
                intent_id: result.intent_id.clone(),
                desk: None,
                pending: false,
            })
        }
        PlaceOutcome::Pending(pending) => Ok(ExchangeOrder {
            symbol: symbol_name(&backend.id),
            order_id: pending.intent_id.parse::<u64>().unwrap_or(0),
            order_list_id: ORDER_LIST_ID,
            client_order_id,
            orig_client_order_id: None,
            transact_time: now_ms(),
            price: price.unwrap_or(Fixed::ZERO),
            orig_qty: volume,
            executed_qty: Fixed::ZERO,
            cummulative_quote_qty: Fixed::ZERO,
            status: "PENDING_NEW".to_string(),
            time_in_force: if tif.is_empty() {
                "GTC".to_string()
            } else {
                tif
            },
            order_type: exchange_order_type(requested.as_str(), post_only),
            side: exchange_side(side),
            stop_price,
            iceberg_qty: display_volume.unwrap_or(Fixed::ZERO),
            time: now_ms(),
            update_time: now_ms(),
            is_working: false,
            working_time: now_ms(),
            self_trade_prevention_mode: "NONE".to_string(),
            orig_quote_order_qty: if volume_unit == VolumeUnit::Quote {
                volume
            } else {
                Fixed::ZERO
            },
            fills: (response_type == "FULL").then_some(Vec::new()),
            intent_id: Some(pending.intent_id),
            desk: None,
            pending: true,
        }),
    }
}

/// Atomic cancel-replace surface. The old order is resolved by id/client id,
/// canceled synchronously, and only then is the replacement placed; with
/// `STOP_ON_FAILURE` a cancel that is not terminal aborts before placement.
pub(crate) async fn cancel_replace_inner(
    app: &DemoApp,
    params: CancelReplaceParams,
) -> Result<ExchangeOrder, ExchangeError> {
    let mode = params
        .cancel_replace_mode
        .as_deref()
        .unwrap_or("STOP_ON_FAILURE")
        .to_ascii_uppercase();
    if !matches!(mode.as_str(), "STOP_ON_FAILURE" | "ALLOW_FAILURE") {
        return Err(ExchangeError::new(
            400,
            -1100,
            "Invalid cancelReplaceMode; expected STOP_ON_FAILURE or ALLOW_FAILURE.",
        ));
    }
    if params.cancel_order_id.is_none() && params.orig_client_order_id.is_none() {
        return Err(ExchangeError::new(
            400,
            -1102,
            "Either cancelOrderId or origClientOrderId must be sent.",
        ));
    }
    let user = params.user_id.unwrap_or(0);
    let canceled = cancel_inner(
        app,
        CancelParams {
            symbol: params.symbol.clone(),
            order_id: params.cancel_order_id,
            orig_client_order_id: params.orig_client_order_id.clone(),
            new_client_order_id: params.cancel_new_client_order_id.clone(),
            wait_ms: params.wait_ms,
            user_id: Some(user),
        },
    )
    .await;
    let failed_cancel = match &canceled {
        Ok(order) => order.status != "CANCELED",
        Err(_) => true,
    };
    if failed_cancel && mode == "STOP_ON_FAILURE" {
        return canceled.and_then(|order| {
            Err(ExchangeError::new(
                409,
                -2011,
                format!(
                    "Cancel-replace stopped before placement; order status is {}.",
                    order.status
                ),
            ))
        });
    }
    place_inner(
        app,
        PlaceParams {
            symbol: params.symbol,
            side: params.side,
            order_type: params.order_type,
            time_in_force: params.time_in_force,
            quantity: params.quantity,
            quote_order_qty: params.quote_order_qty,
            price: params.price,
            stop_price: None,
            reduce_only: None,
            iceberg_qty: None,
            new_client_order_id: params.new_client_order_id,
            new_order_resp_type: params.new_order_resp_type,
            wait_ms: params.wait_ms,
            good_till_date: None,
            user_id: Some(user),
        },
    )
    .await
}

/// Recover quote totals for a whole page with one retained-event scan.
/// A limit price is not an execution price. An incomplete total is unknown.
async fn apply_spot_quotes(backend: &crate::state::EngineBackend, orders: &mut [ExchangeOrder]) {
    if backend.product != crate::freeze::Product::Spot
        || !orders.iter().any(|order| order.executed_qty > Fixed::ZERO)
    {
        return;
    }
    let events = backend.trade_fill_events().await;
    let events = events.as_deref().map(Vec::as_slice).unwrap_or_default();
    project_spot_quotes(orders, events);
}

fn project_spot_quotes(orders: &mut [ExchangeOrder], events: &[MatchEvent]) {
    let mut by_sequence: HashMap<u64, usize> = orders
        .iter()
        .enumerate()
        .filter(|(_, order)| order.executed_qty > Fixed::ZERO)
        .map(|(index, order)| (order.order_id, index))
        .collect();
    let mut totals = vec![Some((0i128, 0i128)); orders.len()];
    for event in events.iter().rev() {
        match event.kind {
            MatchEventKind::Amended => {
                if let Some(previous) = event.previous_sequence
                    && let Some(&index) = by_sequence.get(&event.order_sequence)
                {
                    by_sequence.entry(previous).or_insert(index);
                }
            }
            MatchEventKind::Fill => {
                for sequence in [Some(event.order_sequence), event.counterparty_sequence]
                    .into_iter()
                    .flatten()
                {
                    let Some(&index) = by_sequence.get(&sequence) else {
                        continue;
                    };
                    totals[index] = totals[index].and_then(|(qty, quote)| {
                        if event.error.contains(
                            matchengine_raft::order_book::MatchErrorCode::NotionalOverflow,
                        ) {
                            return None;
                        }
                        Some((
                            qty.checked_add(event.volume.raw())?,
                            quote.checked_add(event.quote_volume.raw())?,
                        ))
                    });
                }
            }
            _ => {}
        }
    }
    for (order, total) in orders.iter_mut().zip(totals) {
        if order.executed_qty > Fixed::ZERO {
            order.cummulative_quote_qty = match total {
                Some((qty, quote)) if qty == order.executed_qty.raw() => Fixed::from_raw(quote),
                _ => Fixed::from_units(-1),
            };
        }
    }
}

fn exchange_order_from_summary(
    target: &str,
    summary: &crate::state::ExchangeOrderSummary,
    orig_client_order_id: Option<String>,
    client_order_id_override: Option<String>,
) -> ExchangeOrder {
    let engine_order = &summary.engine_order;
    let client_order_id = client_order_id_override
        .or_else(|| summary.client_order_id.clone())
        .unwrap_or_else(|| format!("seq-{}", summary.engine_sequence.unwrap_or(0)));
    let status = summary.status.clone();
    ExchangeOrder {
        symbol: symbol_name(target),
        order_id: summary.engine_sequence.unwrap_or(0),
        order_list_id: ORDER_LIST_ID,
        client_order_id,
        orig_client_order_id,
        transact_time: engine_order.timestamp,
        price: summary.price,
        orig_qty: summary.volume,
        executed_qty: summary.filled_volume,
        cummulative_quote_qty: Fixed::notional(summary.price, summary.filled_volume)
            .unwrap_or(Fixed::ZERO),
        status: status.clone(),
        time_in_force: exchange_tif(engine_order.tif),
        order_type: exchange_order_type_from_order(engine_order),
        side: if summary.side_buy { "BUY" } else { "SELL" }.to_string(),
        stop_price: engine_order.stop_price,
        iceberg_qty: engine_order.display_volume,
        time: engine_order.timestamp,
        update_time: engine_order.timestamp,
        is_working: matches!(
            status.as_str(),
            "NEW" | "PARTIALLY_FILLED" | "PENDING_CANCEL" | "PENDING_AMEND"
        ),
        working_time: engine_order.timestamp,
        self_trade_prevention_mode: "NONE".to_string(),
        orig_quote_order_qty: if engine_order.volume_unit == VolumeUnit::Quote {
            engine_order.requested_volume
        } else {
            Fixed::ZERO
        },
        fills: None,
        intent_id: Some(summary.intent_id.to_string()),
        desk: None,
        pending: false,
    }
}

pub(crate) async fn cancel_inner(
    app: &DemoApp,
    params: CancelParams,
) -> Result<ExchangeOrder, ExchangeError> {
    cancel_inner_with(app, params, false).await
}

pub(crate) async fn perp_cancel_inner(
    app: &DemoApp,
    params: CancelParams,
) -> Result<ExchangeOrder, ExchangeError> {
    cancel_inner_with(app, params, true).await
}

async fn cancel_inner_with(
    app: &DemoApp,
    params: CancelParams,
    perp: bool,
) -> Result<ExchangeOrder, ExchangeError> {
    let backend = resolve_exchange_backend(app, &params.symbol, perp)?;
    let user = params.user_id.unwrap_or(0);
    let (sequence, summary, orig_client_order_id) = if let Some(order_id) = params.order_id {
        if let Some(summary) = backend.exchange_summary_by_sequence(order_id).await? {
            (order_id, summary, params.orig_client_order_id.clone())
        } else if !perp
            && let Some(engine_order) = backend.engine_order_linearizable(order_id).await?
        {
            if engine_order.owner_id != Some(user) {
                return Err(ExchangeError::new(400, -2011, "Unknown order sent."));
            }
            let result = backend
                .cancel(CancelTicket {
                    user_id: user,
                    target: backend.id.clone(),
                    side: engine_order.side,
                    price: engine_order.price,
                    sequence: order_id,
                    wait_ms: params.wait_ms,
                })
                .await?;
            if let Some(error) = result.error.clone() {
                return Err(ExchangeError::new(400, -2010, error));
            }
            if result.status == "REJECTED" {
                return Err(ExchangeError::new(400, -2011, "Unknown order sent."));
            }
            let mut order = exchange_order_from_engine(&backend.id, &engine_order);
            if let Some(orig) = params.orig_client_order_id.clone() {
                order.orig_client_order_id = Some(orig);
            }
            if let Some(client) = params.new_client_order_id.clone() {
                order.client_order_id = client;
            }
            let pending_cancel = result.status == "PENDING_CANCEL"
                || result.state.as_deref() == Some("pending_cancel");
            if pending_cancel {
                order.status = "PENDING_CANCEL".to_string();
                order.is_working = true;
            } else if matches!(
                result.status.as_str(),
                "CANCELED" | "FILLED" | "EXPIRED" | "REJECTED"
            ) {
                order.status = result.status.clone();
                order.is_working = false;
            }
            order.transact_time = now_ms();
            order.update_time = now_ms();
            apply_spot_quotes(&backend, std::slice::from_mut(&mut order)).await;
            return Ok(order);
        } else {
            return Err(ExchangeError::new(400, -2011, "Unknown order sent."));
        }
    } else if let Some(client_id) = params.orig_client_order_id.as_deref() {
        let summary = backend
            .exchange_summary_by_client_id(user, client_id)
            .await?
            .ok_or_else(|| ExchangeError::new(400, -2011, "Unknown order sent."))?;
        let sequence = summary.engine_sequence.ok_or_else(|| {
            ExchangeError::new(
                400,
                -2011,
                "Order has no engine sequence yet; retry after it is accepted.",
            )
        })?;
        (sequence, summary, Some(client_id.to_string()))
    } else {
        return Err(ExchangeError::new(
            400,
            -1102,
            "Either orderId or origClientOrderId must be sent.",
        ));
    };
    let result = app
        .cancel(CancelTicket {
            user_id: user,
            target: backend.id.clone(),
            side: if summary.side_buy {
                OrderSide::Buy
            } else {
                OrderSide::Sell
            },
            price: summary.price,
            sequence,
            wait_ms: params.wait_ms,
        })
        .await?;
    if let Some(error) = result.error.clone() {
        return Err(ExchangeError::new(400, -2010, error));
    }
    if result.status == "REJECTED" {
        return Err(ExchangeError::new(400, -2011, "Unknown order sent."));
    }
    let latest = backend
        .exchange_summary_by_sequence(sequence)
        .await?
        .unwrap_or(summary);
    let orig_client_order_id = orig_client_order_id.or_else(|| latest.client_order_id.clone());
    let mut order = exchange_order_from_summary(
        &backend.id,
        &latest,
        orig_client_order_id,
        params.new_client_order_id,
    );
    let pending_cancel =
        result.status == "PENDING_CANCEL" || result.state.as_deref() == Some("pending_cancel");
    if pending_cancel {
        order.status = "PENDING_CANCEL".to_string();
        order.is_working = true;
    } else if matches!(
        result.status.as_str(),
        "CANCELED" | "FILLED" | "EXPIRED" | "REJECTED"
    ) {
        order.status = result.status.clone();
        order.is_working = false;
    }
    order.transact_time = now_ms();
    order.update_time = now_ms();
    apply_spot_quotes(&backend, std::slice::from_mut(&mut order)).await;
    Ok(order)
}

pub(crate) async fn query_order_inner(
    app: &DemoApp,
    params: QueryOrderParams,
) -> Result<ExchangeOrder, ExchangeError> {
    query_order_inner_with(app, params, false).await
}

pub(crate) async fn perp_query_order_inner(
    app: &DemoApp,
    params: QueryOrderParams,
) -> Result<ExchangeOrder, ExchangeError> {
    query_order_inner_with(app, params, true).await
}

async fn query_order_inner_with(
    app: &DemoApp,
    params: QueryOrderParams,
    perp: bool,
) -> Result<ExchangeOrder, ExchangeError> {
    let backend = resolve_exchange_backend(app, &params.symbol, perp)?;
    let user = params.user_id.unwrap_or(0);
    let summary = if let Some(order_id) = params.order_id {
        backend
            .exchange_summary_by_sequence(order_id)
            .await?
            .ok_or_else(|| ExchangeError::new(400, -2011, "Unknown order sent."))?
    } else if let Some(client_id) = params.orig_client_order_id.as_deref() {
        backend
            .exchange_summary_by_client_id(user, client_id)
            .await?
            .ok_or_else(|| ExchangeError::new(400, -2011, "Unknown order sent."))?
    } else {
        return Err(ExchangeError::new(
            400,
            -1102,
            "Either orderId or origClientOrderId must be sent.",
        ));
    };
    let mut order = exchange_order_from_summary(
        &backend.id,
        &summary,
        params.orig_client_order_id.clone(),
        None,
    );
    if order.orig_client_order_id.is_none() {
        order.orig_client_order_id = summary.client_order_id.clone();
    }
    apply_spot_quotes(&backend, std::slice::from_mut(&mut order)).await;
    Ok(order)
}

async fn cancel_all_orders_inner(
    backend: &std::sync::Arc<crate::state::EngineBackend>,
    user: u64,
    side: Option<OrderSide>,
) -> Result<serde_json::Value, ExchangeError> {
    let orders = backend
        .open_orders_for_owner(user)
        .await
        .map_err(ExchangeError::from)?;
    let mut report = crate::state::CancelOutcomeReport::default();
    for order in orders {
        if side.is_some_and(|wanted| wanted != order.side) {
            continue;
        }
        match backend
            .cancel(CancelTicket {
                user_id: user,
                target: backend.id.clone(),
                side: order.side,
                price: order.price,
                sequence: order.sequence,

                wait_ms: None,
            })
            .await
        {
            Ok(result) => {
                if let Some(error) = result.error.clone() {
                    report.errors.push(crate::state::CancelOutcomeEntry {
                        order_id: order.sequence,
                        client_order_id: result.client_order_id.clone(),
                        intent_id: result.intent_id.clone(),
                        status: "REJECTED".to_string(),
                        code: -2010,
                        msg: error,
                    });
                } else {
                    let pending = result.state.as_deref() == Some("pending_cancel");
                    report.cancelled.push(crate::state::CancelOutcomeEntry {
                        order_id: order.sequence,
                        client_order_id: result.client_order_id.clone(),
                        intent_id: result.intent_id.clone(),
                        status: if pending {
                            "PENDING_CANCEL"
                        } else {
                            "CANCELED"
                        }
                        .to_string(),
                        code: 0,
                        msg: "cancel accepted".to_string(),
                    });
                }
            }
            Err(error) => {
                let exchange = ExchangeError::from(error);
                report.errors.push(crate::state::CancelOutcomeEntry {
                    order_id: order.sequence,
                    client_order_id: None,
                    intent_id: None,
                    status: "REJECTED".to_string(),
                    code: exchange.code,
                    msg: exchange.msg,
                });
            }
        }
    }
    Ok(serde_json::json!({
        "symbol": symbol_name(&backend.public_id()),
        "cancelled": report.cancelled,
        "pending": report.pending,
        "errors": report.errors,
    }))
}

fn parse_cancel_all_side(side: Option<&str>) -> Result<Option<OrderSide>, ExchangeError> {
    match side.map(str::trim).filter(|value| !value.is_empty()) {
        None => Ok(None),
        Some(value) => parse_side(value).map(Some),
    }
}

pub(crate) async fn cancel_open_orders_inner(
    app: &DemoApp,
    params: CancelAllOrdersParams,
) -> Result<serde_json::Value, ExchangeError> {
    let symbol = params
        .symbol
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            ExchangeError::new(
                400,
                -1102,
                "Mandatory parameter 'symbol' was not sent, was empty/null, or malformed.",
            )
        })?;
    let backend = app.backend_by_symbol(symbol)?;
    let side = parse_cancel_all_side(params.side.as_deref())?;
    cancel_all_orders_inner(&backend, params.user_id.unwrap_or(0), side).await
}

fn compact_symbol(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn perp_backend_by_symbol(
    app: &DemoApp,
    symbol: &str,
) -> Result<std::sync::Arc<crate::state::EngineBackend>, ExchangeError> {
    let wanted = compact_symbol(symbol);
    if wanted.is_empty() {
        return Err(ExchangeError::new(400, -1121, "Invalid symbol."));
    }
    app.targets()
        .into_iter()
        .find(|backend| {
            if backend.product != crate::freeze::Product::Perpetual {
                return false;
            }
            let id = compact_symbol(&backend.id);
            let label = compact_symbol(&backend.label);
            id == wanted || id.strip_suffix("perp") == Some(wanted.as_str()) || label == wanted
        })
        .ok_or_else(|| ExchangeError::new(400, -1121, "Invalid symbol."))
}

pub(crate) async fn perp_cancel_open_orders_inner(
    app: &DemoApp,
    params: CancelAllOrdersParams,
) -> Result<serde_json::Value, ExchangeError> {
    let symbol = params
        .symbol
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            ExchangeError::new(
                400,
                -1102,
                "Mandatory parameter 'symbol' was not sent, was empty/null, or malformed.",
            )
        })?;
    let backend = perp_backend_by_symbol(app, symbol)?;
    let side = parse_cancel_all_side(params.side.as_deref())?;
    cancel_all_orders_inner(&backend, params.user_id.unwrap_or(0), side).await
}

fn derivative_backend_by_symbol(
    app: &DemoApp,
    symbol: &str,
) -> Result<std::sync::Arc<crate::state::EngineBackend>, ExchangeError> {
    let wanted = compact_symbol(symbol);
    if wanted.is_empty() {
        return Err(ExchangeError::new(400, -1121, "Invalid symbol."));
    }
    app.targets()
        .into_iter()
        .find(|backend| {
            if !matches!(
                backend.product,
                crate::freeze::Product::Perpetual | crate::freeze::Product::Delivery
            ) {
                return false;
            }
            let id = compact_symbol(&backend.id);
            id == wanted
                || id.strip_suffix("perp") == Some(wanted.as_str())
                || wanted.strip_suffix("perp") == Some(id.as_str())
                || compact_symbol(&backend.public_symbol()) == wanted
                || compact_symbol(&backend.label) == wanted
                || compact_symbol(backend.market_data_symbol()) == wanted
        })
        .ok_or_else(|| ExchangeError::new(400, -1121, "Invalid symbol."))
}

pub(crate) async fn open_orders_inner_for(
    app: &DemoApp,
    params: OpenOrdersParams,
    derivative: bool,
) -> Result<(Vec<ExchangeOrder>, Option<EventId>), ExchangeError> {
    let user = params.user_id.unwrap_or(0);
    let (backends, version) = match params.symbol.as_deref() {
        Some(symbol) => {
            let backend = if derivative {
                derivative_backend_by_symbol(app, symbol)?
            } else {
                app.backend_by_symbol(symbol)?
            };
            // Capture the engine cursor before the owner-indexed order read:
            // an event arriving while the snapshot is built leaves it
            // conservatively stale rather than silently dropping an update.
            let version = backend.events_version().await;
            (vec![backend], version)
        }
        None => {
            let backends: Vec<std::sync::Arc<crate::state::EngineBackend>> = app
                .targets()
                .into_iter()
                .filter(|backend| {
                    if derivative {
                        matches!(
                            backend.product,
                            crate::freeze::Product::Perpetual | crate::freeze::Product::Delivery
                        )
                    } else {
                        backend.product == crate::freeze::Product::Spot
                    }
                })
                .collect();
            (backends, None)
        }
    };
    let mut orders = Vec::new();
    for backend in backends {
        let start = orders.len();
        let rows = backend.user_open_orders(user).await?;
        for row in rows {
            let mut order = if let Some(summary) = &row.summary {
                exchange_order_from_summary(&backend.id, summary, None, None)
            } else {
                exchange_order_from_engine(&backend.id, &row.engine_order)
            };
            order.desk = Some(row.projection);
            orders.push(order);
        }
        apply_spot_quotes(&backend, &mut orders[start..]).await;
    }
    Ok((orders, version))
}

pub(crate) async fn account_inner(
    app: &DemoApp,
    params: AccountParams,
) -> Result<ExchangeAccount, ExchangeError> {
    let user = params.user_id.unwrap_or(0);
    let target = match params.symbol.as_deref() {
        Some(symbol) => app.backend_by_symbol(symbol)?.id.clone(),
        None => app
            .targets()
            .first()
            .map(|target| target.id.clone())
            .ok_or_else(|| ExchangeError::new(400, -1121, "Invalid symbol."))?,
    };
    let assets = app.assets(&target, user).await?;
    Ok(ExchangeAccount {
        maker_commission: 0,
        taker_commission: 0,
        buyer_commission: 0,
        seller_commission: 0,
        can_trade: true,
        can_withdraw: false,
        can_deposit: false,
        update_time: now_ms(),
        account_type: "SPOT".to_string(),
        balances: assets
            .balances
            .into_iter()
            .map(|balance| ExchangeBalance {
                asset: balance.asset,
                free: balance.free,
                locked: balance.locked,
            })
            .collect(),
        permissions: vec!["SPOT".to_string()],
    })
}

pub(crate) async fn exchange_info_inner(app: &DemoApp) -> Result<ExchangeInfo, ExchangeError> {
    app.trigger_phase_refresh();
    let mut symbols = Vec::new();
    for backend in app.targets() {
        if backend.product != crate::freeze::Product::Spot {
            continue;
        }
        let config = backend.symbol_config().await?;
        let info = backend.info_resolved().await;
        symbols.push(exchange_symbol(&info, &config));
    }
    Ok(ExchangeInfo {
        timezone: "UTC".to_string(),
        server_time: now_ms(),
        rate_limits: Vec::new(),
        exchange_filters: Vec::new(),
        symbols,
    })
}

fn asset_class_label(class: AssetClass) -> &'static str {
    match class {
        AssetClass::Fiat => "fiat",
        AssetClass::Stablecoin => "stablecoin",
        AssetClass::Crypto => "crypto",
        AssetClass::Equity => "equity",
        AssetClass::Etf => "etf",
        AssetClass::Unknown => "unknown",
    }
}

fn fee_asset_policy_label(policy: FeeAssetPolicy) -> &'static str {
    match policy {
        FeeAssetPolicy::Received => "received",
        FeeAssetPolicy::Quote => "quote",
        FeeAssetPolicy::Base => "base",
    }
}

fn exchange_symbol(info: &crate::state::BackendInfo, config: &SymbolConfig) -> ExchangeSymbol {
    let phase = info.phase.trim().to_ascii_lowercase();
    let trading = phase.is_empty()
        || matches!(
            phase.as_str(),
            "trading" | "listed" | "ready" | "feed_pending"
        );
    let price_decimals = info.price_decimals.unwrap_or(config.price_decimals);
    let quantity_decimals = info
        .quantity_decimals
        .unwrap_or_else(|| fixed_decimal_places(config.base_lot));
    let price_tick = info
        .price_tick
        .clone()
        .unwrap_or_else(|| config.price_tick.to_string());
    let quantity_step = info
        .quantity_step
        .clone()
        .unwrap_or_else(|| config.base_lot.to_string());
    let quote_decimals = info.quote_decimals.unwrap_or(config.quote_asset.decimals);
    ExchangeSymbol {
        symbol: info.symbol.clone(),
        status: if trading { "TRADING" } else { "BREAK" }.to_string(),
        base_asset: config.base_asset.code.clone(),
        base_asset_precision: config.base_asset.decimals,
        quote_asset: config.quote_asset.code.clone(),
        quote_precision: config.quote_asset.decimals,
        quote_asset_precision: config.quote_asset.decimals,
        base_commission_precision: config.base_asset.decimals,
        quote_commission_precision: config.quote_asset.decimals,
        order_types: vec![
            "LIMIT".to_string(),
            "MARKET".to_string(),
            "STOP_LOSS".to_string(),
            "STOP_LOSS_LIMIT".to_string(),
            "LIMIT_MAKER".to_string(),
        ],
        iceberg_allowed: true,
        oco_allowed: false,
        oto_allowed: false,
        quote_order_qty_market_allowed: true,
        allow_trailing_stop: false,
        cancel_replace_allowed: false,
        is_spot_trading_allowed: trading,
        is_margin_trading_allowed: false,
        filters: vec![
            serde_json::json!({
                "filterType": "PRICE_FILTER",
                "minPrice": "0",
                "maxPrice": "0",
                "tickSize": price_tick.clone(),
            }),
            serde_json::json!({
                "filterType": "LOT_SIZE",
                "minQty": "0",
                "maxQty": "0",
                "stepSize": quantity_step.clone(),
            }),
            serde_json::json!({
                "filterType": "MIN_NOTIONAL",
                "minNotional": "0",
                "applyToMarket": true,
                "avgPriceMins": 5,
            }),
        ],
        permissions: vec!["SPOT".to_string()],
        default_self_trade_prevention_mode: "NONE".to_string(),
        price_decimals: Some(price_decimals),
        price_tick: Some(price_tick),
        quantity_decimals: Some(quantity_decimals),
        quantity_step: Some(quantity_step.clone()),
        quote_decimals: Some(quote_decimals),
        market_hours: info.market_hours.clone(),
        symbol_id: Some(config.symbol_id),
        base_asset_class: Some(asset_class_label(config.base_asset.class).to_string()),
        quote_asset_class: Some(asset_class_label(config.quote_asset.class).to_string()),
        fee_asset_policy: Some(fee_asset_policy_label(config.fee_asset_policy).to_string()),
        trading_status: crate::state::trading_status_for_phase(&info.phase).to_string(),
        expiry_date: info.expiry_date,
        last_trade_ts: info.last_trade_ts,
        settlement_ts: info.settlement_ts,
        cutoff_time: info.cutoff_time,
        step_size: Some(quantity_step),
        multiplier: info.multiplier.clone(),
        target_id: info.target_id.clone(),
        label: info.label.clone(),
        phase: info.phase.clone(),
        chain_revision: info.chain_revision,
        group: info.group.clone(),
        market_data: info.market_data,
        market_data_symbol: info.canonical_market_data_symbol.clone(),
        ledger: info.ledger_target > 0,
    }
}

fn exchange_order_from_engine(target: &str, order: &Order) -> ExchangeOrder {
    ExchangeOrder {
        symbol: symbol_name(target),
        order_id: order.sequence,
        order_list_id: ORDER_LIST_ID,
        client_order_id: format!("seq-{}", order.sequence),
        orig_client_order_id: None,
        transact_time: order.timestamp,
        price: order.price,
        orig_qty: order.open_volume(),
        executed_qty: Fixed::ZERO,
        cummulative_quote_qty: Fixed::ZERO,
        status: "NEW".to_string(),
        time_in_force: exchange_tif(order.tif),
        order_type: exchange_order_type_from_order(order),
        side: exchange_side(order.side),
        stop_price: order.stop_price,
        iceberg_qty: order.display_volume,
        time: order.timestamp,
        update_time: order.timestamp,
        is_working: true,
        working_time: order.timestamp,
        self_trade_prevention_mode: "NONE".to_string(),
        orig_quote_order_qty: if order.volume_unit == VolumeUnit::Quote {
            order.requested_volume
        } else {
            Fixed::ZERO
        },
        fills: None,
        intent_id: None,
        desk: None,
        pending: false,
    }
}

fn fill_from_event(event: &MatchEvent, symbol: &SymbolConfig) -> ExchangeFill {
    let (commission_asset, commission) = match event.taker_fee_asset {
        Some(FeeAsset::Base) => (symbol.base_asset.code.clone(), event.taker_fee),
        Some(FeeAsset::Quote) => (symbol.quote_asset.code.clone(), event.taker_fee),
        None => (String::new(), Fixed::ZERO),
    };
    ExchangeFill {
        price: event.price,
        qty: event.volume,
        commission,
        commission_asset,
        trade_id: event_id_number(event.event_id),
    }
}

fn event_id_number(event_id: EventId) -> u64 {
    event_id
        .log_index
        .saturating_mul(1_000)
        .saturating_add(u64::from(event_id.ordinal))
}

fn parse_side(value: &str) -> Result<OrderSide, ExchangeError> {
    match value.to_ascii_uppercase().as_str() {
        "BUY" => Ok(OrderSide::Buy),
        "SELL" => Ok(OrderSide::Sell),
        other => Err(ExchangeError::new(
            400,
            -1100,
            format!("Invalid side {other}; expected BUY or SELL."),
        )),
    }
}

fn parse_decimal(value: Option<&str>, name: &str) -> Result<Fixed, ExchangeError> {
    let value = value.ok_or_else(|| {
        ExchangeError::new(
            400,
            -1102,
            format!("Mandatory parameter '{name}' was not sent, was empty/null, or malformed."),
        )
    })?;
    value.parse::<Fixed>().map_err(|_| {
        ExchangeError::new(
            400,
            -1102,
            format!("Invalid {name} {value:?}; expected an exact decimal."),
        )
    })
}

fn validate_client_order_id(value: &str) -> Result<(), ExchangeError> {
    if value.is_empty() || value.len() > 128 {
        return Err(ExchangeError::new(
            400,
            -1100,
            "newClientOrderId must be 1..=128 characters.",
        ));
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
    {
        return Err(ExchangeError::new(
            400,
            -1100,
            "newClientOrderId contains an unsupported character.",
        ));
    }
    Ok(())
}

fn exchange_status_from_str(state: &str) -> String {
    crate::state::lifecycle_status(state, false, false)
}

fn exchange_side(side: OrderSide) -> String {
    match side {
        OrderSide::Buy => "BUY",
        OrderSide::Sell => "SELL",
    }
    .to_string()
}

fn exchange_order_type(requested: &str, post_only: bool) -> String {
    if post_only {
        "LIMIT_MAKER".to_string()
    } else {
        requested.to_string()
    }
}

fn exchange_order_type_from_order(order: &Order) -> String {
    if order.post_only {
        "LIMIT_MAKER".to_string()
    } else if order.stop_price > Fixed::ZERO {
        if order.live == OrderType::Market {
            "STOP_LOSS".to_string()
        } else {
            "STOP_LOSS_LIMIT".to_string()
        }
    } else if order.live == OrderType::Market {
        "MARKET".to_string()
    } else {
        "LIMIT".to_string()
    }
}

fn exchange_tif(tif: TimeInForce) -> String {
    match tif {
        TimeInForce::Gtc => "GTC",
        TimeInForce::Ioc => "IOC",
        TimeInForce::Fok => "FOK",
        TimeInForce::Gtd(_) => "GTD",
        TimeInForce::Day => "GTC",
    }
    .to_string()
}

fn symbol_name(target: &str) -> String {
    target.to_ascii_uppercase()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn next_client_id() -> u64 {
    use std::sync::atomic::AtomicU64;
    use std::sync::atomic::Ordering;
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// Order/fill history endpoints (#63k)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryOrdersParams {
    pub symbol: String,
    #[serde(default)]
    pub order_id: Option<u64>,
    #[serde(default)]
    pub from_id: Option<u64>,
    #[serde(default)]
    pub start_time: Option<u64>,
    #[serde(default)]
    pub end_time: Option<u64>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub cursor: Option<u64>,
    #[serde(default)]
    pub before: Option<u64>,
    #[serde(default, alias = "user_id")]
    pub user_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeHistoryParams {
    pub symbol: String,
    #[serde(default)]
    pub order_id: Option<u64>,
    #[serde(default)]
    pub from_id: Option<u64>,
    #[serde(default)]
    pub start_time: Option<u64>,
    #[serde(default)]
    pub end_time: Option<u64>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub before: Option<String>,
    #[serde(default, alias = "user_id")]
    pub user_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IncomeParams {
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default)]
    pub income_type: Option<String>,
    #[serde(default)]
    pub start_time: Option<u64>,
    #[serde(default)]
    pub end_time: Option<u64>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub before: Option<String>,
    #[serde(default, alias = "user_id")]
    pub user_id: Option<u64>,
}

fn history_limit(limit: Option<usize>, default: usize) -> Result<usize, ExchangeError> {
    let limit = limit.unwrap_or(default);
    if !(1..=1_000).contains(&limit) {
        return Err(ExchangeError::new(
            400,
            -1130,
            "Invalid limit; expected 1..=1000.",
        ));
    }
    Ok(limit)
}

fn history_response(rows: Vec<ExchangeOrder>, next_cursor: Option<u64>) -> HttpResponse {
    let mut response = HttpResponse::Ok();
    if let Some(next) = next_cursor {
        response.insert_header(("X-Next-Cursor", next.to_string()));
        response.insert_header(("X-Has-More", "true"));
    } else {
        response.insert_header(("X-Has-More", "false"));
    }
    response.json(rows)
}

fn history_values_response(
    rows: Vec<serde_json::Value>,
    next_cursor: Option<String>,
) -> HttpResponse {
    let mut response = HttpResponse::Ok();
    if let Some(next) = next_cursor {
        response.insert_header(("X-Next-Cursor", next));
        response.insert_header(("X-Has-More", "true"));
    } else {
        response.insert_header(("X-Has-More", "false"));
    }
    response.json(rows)
}

#[get("/api/v3/allOrders")]
pub async fn spot_all_orders(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    query: web::Query<HistoryOrdersParams>,
) -> HttpResponse {
    let params = query.into_inner();
    let usage = match rate_charge(&app, &request, params.user_id, 10, 0).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match all_orders_inner(&app, params, false).await {
        Ok((rows, next)) => history_response(rows, next),
        Err(error) => error.response(),
    };
    finish_rate(usage, response)
}

#[get("/fapi/v1/allOrders")]
pub async fn perp_all_orders(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    query: web::Query<HistoryOrdersParams>,
) -> HttpResponse {
    let params = query.into_inner();
    let usage = match rate_charge(&app, &request, params.user_id, 5, 0).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match all_orders_inner(&app, params, true).await {
        Ok((rows, next)) => history_response(rows, next),
        Err(error) => error.response(),
    };
    finish_rate(usage, response)
}

fn projection_route<'a>(
    app: &'a DemoApp,
    backend: &'a crate::state::EngineBackend,
    perp: bool,
    user: u64,
) -> Option<(
    &'a crate::history_projection::ProjectionHistoryStore,
    &'a str,
    u64,
)> {
    let store = app.history_projection();
    if !store.is_enabled() {
        return None;
    }
    let stream = backend.history_projection_stream(user)?;
    let filter = backend.history_projection_filter(perp)?;
    Some((store.as_ref(), stream, filter))
}

fn projected_order_type(row: &ProjectedOrderRow) -> String {
    if row.post_only {
        "LIMIT_MAKER".to_string()
    } else if row.stop_price > Fixed::ZERO {
        if row.order_kind == 1 {
            "STOP_LOSS".to_string()
        } else {
            "STOP_LOSS_LIMIT".to_string()
        }
    } else if row.order_kind == 1 {
        "MARKET".to_string()
    } else {
        "LIMIT".to_string()
    }
}

fn exchange_order_from_projection(
    target: &str,
    row: &ProjectedOrderRow,
    perp: bool,
) -> ExchangeOrder {
    let sequence = row.engine_sequence.unwrap_or(0);
    let client_order_id = row
        .client_order_id
        .clone()
        .unwrap_or_else(|| format!("seq-{sequence}"));
    let status = crate::state::lifecycle_status(&row.state, row.cancel_pending, row.pending_amend);
    let implied_quote = Fixed::notional(row.price, row.filled_volume).unwrap_or(Fixed::ZERO);
    let cummulative_quote_qty = if perp {
        implied_quote
    } else {
        row.filled_notional.unwrap_or(implied_quote)
    };
    ExchangeOrder {
        symbol: symbol_name(target),
        order_id: sequence,
        order_list_id: ORDER_LIST_ID,
        client_order_id,
        orig_client_order_id: None,
        transact_time: row.engine_timestamp,
        price: row.price,
        orig_qty: row.volume,
        executed_qty: row.filled_volume,
        cummulative_quote_qty,
        status: status.clone(),
        time_in_force: row.time_in_force.clone(),
        order_type: projected_order_type(row),
        side: if row.side_buy { "BUY" } else { "SELL" }.to_string(),
        stop_price: row.stop_price,
        iceberg_qty: row.display_volume,
        time: row.engine_timestamp,
        update_time: row.engine_timestamp,
        is_working: matches!(
            status.as_str(),
            "NEW" | "PARTIALLY_FILLED" | "PENDING_CANCEL" | "PENDING_AMEND"
        ),
        working_time: row.engine_timestamp,
        self_trade_prevention_mode: "NONE".to_string(),
        orig_quote_order_qty: if row.volume_unit == 1 {
            row.requested_volume
        } else {
            Fixed::ZERO
        },
        fills: None,
        intent_id: Some(row.order_id.to_string()),
        desk: None,
        pending: false,
    }
}

pub(crate) async fn all_orders_inner(
    app: &DemoApp,
    params: HistoryOrdersParams,
    perp: bool,
) -> Result<(Vec<ExchangeOrder>, Option<u64>), ExchangeError> {
    let backend = resolve_exchange_backend(app, &params.symbol, perp)?;
    let user = params.user_id.unwrap_or(0);
    let limit = history_limit(params.limit, 500)?;
    let start_time = params.start_time;
    let end_time = params.end_time;
    let from_id = params.from_id;

    if let Some((store, stream, filter_id)) = projection_route(app, &backend, perp, user) {
        if let Some(order_id) = params.order_id {
            let Some(row) = store
                .order_by_sequence(stream, perp, filter_id, user, order_id)
                .await?
            else {
                return Ok((Vec::new(), None));
            };
            let in_range = start_time.is_none_or(|start| row.engine_timestamp >= start)
                && end_time.is_none_or(|end| row.engine_timestamp <= end)
                && from_id.is_none_or(|floor| row.created_seq >= floor);
            let rows = if in_range {
                vec![exchange_order_from_projection(&backend.id, &row, perp)]
            } else {
                Vec::new()
            };
            return Ok((rows, None));
        }
        let before = params.before.or(params.cursor).unwrap_or(u64::MAX);
        let before_seq = (before != u64::MAX).then_some(before);
        let rows = store
            .orders_page(OrderQuery {
                stream: stream.to_string(),
                perp,
                filter_id,
                user,
                before_seq,
                from_id,
                start_time,
                end_time,
                limit: limit.saturating_add(1),
            })
            .await?;
        let has_more = rows.len() > limit;
        let next_cursor = has_more
            .then(|| rows.get(limit.saturating_sub(1)).map(|row| row.created_seq))
            .flatten();
        let order_rows = rows
            .iter()
            .take(limit)
            .map(|row| exchange_order_from_projection(&backend.id, row, perp))
            .collect();
        return Ok((order_rows, next_cursor));
    }

    if let Some(order_id) = params.order_id {
        let Some(summary) = backend.exchange_summary_by_sequence(order_id).await? else {
            return Ok((Vec::new(), None));
        };
        if summary.user != user {
            return Ok((Vec::new(), None));
        }
        let time = summary.engine_order.timestamp;
        let in_range = start_time.is_none_or(|start| time >= start)
            && end_time.is_none_or(|end| time <= end)
            && from_id.is_none_or(|floor| summary.created_seq >= floor);
        let rows = if in_range {
            vec![exchange_order_from_summary(
                &backend.id,
                &summary,
                None,
                None,
            )]
        } else {
            Vec::new()
        };
        let mut rows = rows;
        apply_spot_quotes(&backend, &mut rows).await;
        return Ok((rows, None));
    }

    let mut before = params.before.or(params.cursor).unwrap_or(u64::MAX);
    let mut matched: Vec<(ExchangeOrder, u64)> = Vec::new();
    let mut scanned = 0usize;
    while matched.len() <= limit && scanned < 10_000 {
        let page = backend.history_summaries(user, before, 1_000).await?;
        if page.is_empty() {
            break;
        }
        let page_len = page.len();
        let page_last_created = page.last().map(|summary| summary.created_seq);
        let mut overflow = false;
        for summary in page {
            scanned += 1;
            let time = summary.engine_order.timestamp;
            let in_range = start_time.is_none_or(|start| time >= start)
                && end_time.is_none_or(|end| time <= end)
                && from_id.is_none_or(|floor| summary.created_seq >= floor);
            if !in_range {
                continue;
            }
            let created_seq = summary.created_seq;
            matched.push((
                exchange_order_from_summary(&backend.id, &summary, None, None),
                created_seq,
            ));
            if matched.len() > limit {
                overflow = true;
                break;
            }
        }
        if overflow {
            break;
        }
        let Some(last_created) = page_last_created else {
            break;
        };
        if page_len < 1_000 || last_created == 0 {
            break;
        }
        before = last_created;
    }
    let has_more = matched.len() > limit;
    let next_cursor = if has_more {
        matched.get(limit.saturating_sub(1)).map(|(_, seq)| *seq)
    } else {
        None
    };
    matched.truncate(limit);
    let mut rows: Vec<_> = matched.into_iter().map(|(order, _)| order).collect();
    apply_spot_quotes(&backend, &mut rows).await;
    Ok((rows, next_cursor))
}

async fn resolve_history_order(
    backend: &crate::state::EngineBackend,
    perp: bool,
    sequence: u64,
    cache: &mut HashMap<u64, Option<crate::state::HistoryOrderRef>>,
) -> Option<crate::state::HistoryOrderRef> {
    if let Some(hit) = cache.get(&sequence) {
        return hit.clone();
    }
    let resolved = if perp {
        if let Some(perp) = backend.perp() {
            perp.order_by_sequence(sequence)
                .await
                .ok()
                .flatten()
                .map(|view| crate::state::HistoryOrderRef {
                    user: view.order.user,
                    intent_id: view.order.id,
                    client_order_id: view.client_order_id.clone(),
                    time: view.order.engine_order.timestamp,
                })
        } else {
            None
        }
    } else {
        backend
            .ledger_view_by_sequence(sequence)
            .await
            .ok()
            .flatten()
            .map(|view| crate::state::HistoryOrderRef {
                user: view.order.user,
                intent_id: view.order.id,
                client_order_id: view.client_order_id.clone(),
                time: view.order.engine_order.timestamp,
            })
    };
    cache.insert(sequence, resolved.clone());
    resolved
}

fn fee_asset_code(asset: Option<FeeAsset>, symbol: &SymbolConfig) -> String {
    match asset {
        Some(FeeAsset::Base) => symbol.base_asset.code.clone(),
        Some(FeeAsset::Quote) => symbol.quote_asset.code.clone(),
        None => symbol.quote_asset.code.clone(),
    }
}

fn opposite_side(side: OrderSide) -> OrderSide {
    match side {
        OrderSide::Buy => OrderSide::Sell,
        OrderSide::Sell => OrderSide::Buy,
    }
}

fn side_upper(side: OrderSide) -> &'static str {
    match side {
        OrderSide::Buy => "BUY",
        OrderSide::Sell => "SELL",
    }
}

struct TradeHistoryRow {
    symbol: String,
    quote_asset: String,
    trade_id: u64,
    order_sequence: u64,
    side: OrderSide,
    price: Fixed,
    qty: Fixed,
    quote_qty: Fixed,
    time: u64,
    fee: Fixed,
    fee_asset: String,
    is_maker: bool,
    intent_id: u128,
    client_order_id: Option<String>,
    realized_pnl: Fixed,
}

/// MatchEvent has no wall clock. Use the taker's intake time for both
/// participants, including a maker whose own order predates the fill.
async fn counterparty_times(
    backend: &crate::state::EngineBackend,
    orders: &HashMap<u64, crate::state::HistoryOrderRef>,
    events: &[MatchEvent],
) -> Result<HashMap<u64, u64>, ExchangeError> {
    use futures::{StreamExt, TryStreamExt};

    // A taker may have rested and been repriced since its initial fill.
    // Resolve only distinct missing takers for this user's maker fills.
    let mut current = HashMap::new();
    let mut needed = HashMap::new();
    for event in events.iter().rev() {
        let sequence = event.order_sequence;
        if event.kind == MatchEventKind::Amended {
            if let Some(previous) = event.previous_sequence {
                current.insert(
                    previous,
                    current.get(&sequence).copied().unwrap_or(sequence),
                );
            }
        } else if event.kind == MatchEventKind::Fill
            && !orders.contains_key(&sequence)
            && event
                .counterparty_sequence
                .is_some_and(|maker| orders.contains_key(&maker))
        {
            needed.insert(
                sequence,
                current.get(&sequence).copied().unwrap_or(sequence),
            );
        }
    }
    futures::stream::iter(needed)
        .map(|(sequence, latest)| async move {
            let summary = backend.exchange_summary_by_sequence(latest).await?;
            Ok::<_, ApiError>((
                sequence,
                summary.map_or(0, |row| row.engine_order.timestamp),
            ))
        })
        .buffer_unordered(8)
        .try_collect()
        .await
        .map_err(ExchangeError::from)
}

async fn collect_trade_rows(
    backend: &crate::state::EngineBackend,
    perp: bool,
    user: u64,
    order_filter: Option<u64>,
) -> Result<Vec<TradeHistoryRow>, ExchangeError> {
    let symbol_config: SymbolConfig = backend.symbol_config().await?;
    let symbol = symbol_name(&backend.id);
    let quote_asset = symbol_config.quote_asset.code.clone();
    let mut user_orders = backend
        .history_order_refs(user)
        .await
        .map_err(ExchangeError::from)?;
    let fill_events = backend
        .trade_fill_events()
        .await
        .map_err(ExchangeError::from)?;
    if let Some(orders) = &mut user_orders {
        crate::state::HistoryOrderRef::include_prior_sequences(orders, &fill_events);
    }
    let mut cache: HashMap<u64, Option<crate::state::HistoryOrderRef>> = HashMap::new();
    let mut rows: Vec<TradeHistoryRow> = Vec::new();
    let times = match &user_orders {
        Some(orders) => counterparty_times(backend, orders, &fill_events).await?,
        None => HashMap::new(),
    };
    for fill in fill_events.iter() {
        if fill.kind != matchengine_raft::match_result::MatchEventKind::Fill {
            continue;
        }
        let taker = if let Some(orders) = &user_orders {
            match orders.get(&fill.order_sequence) {
                Some(order) => Some(order.clone()),
                None if order_filter == Some(fill.order_sequence) => {
                    resolve_history_order(backend, perp, fill.order_sequence, &mut cache).await
                }
                None => None,
            }
        } else {
            resolve_history_order(backend, perp, fill.order_sequence, &mut cache).await
        };
        let maker_seq = fill.counterparty_sequence;
        let maker = match maker_seq {
            Some(sequence) => {
                if let Some(orders) = &user_orders {
                    match orders.get(&sequence) {
                        Some(order) => Some(order.clone()),
                        None if order_filter == Some(sequence) => {
                            resolve_history_order(backend, perp, sequence, &mut cache).await
                        }
                        None => None,
                    }
                } else {
                    resolve_history_order(backend, perp, sequence, &mut cache).await
                }
            }
            None => None,
        };
        // Never substitute the read clock for a missing historical timestamp.
        let time = taker
            .as_ref()
            .map(|order| order.time)
            .or_else(|| times.get(&fill.order_sequence).copied())
            .unwrap_or(0);
        let trade_id = crate::options_api::trade_id(fill);
        if let Some(order) = &taker
            && order.user == user
        {
            rows.push(TradeHistoryRow {
                symbol: symbol.clone(),
                quote_asset: quote_asset.clone(),
                trade_id,
                order_sequence: fill.order_sequence,
                side: fill.side,
                price: fill.price,
                qty: fill.volume,
                quote_qty: fill.quote_volume,
                time,
                fee: fill.taker_fee,
                fee_asset: fee_asset_code(fill.taker_fee_asset, &symbol_config),
                is_maker: false,
                intent_id: order.intent_id,
                client_order_id: order.client_order_id.clone(),
                realized_pnl: Fixed::ZERO,
            });
        }
        if let (Some(sequence), Some(order)) = (maker_seq, &maker)
            && order.user == user
        {
            rows.push(TradeHistoryRow {
                symbol: symbol.clone(),
                quote_asset: quote_asset.clone(),
                trade_id,
                order_sequence: sequence,
                side: opposite_side(fill.side),
                price: fill.price,
                qty: fill.volume,
                quote_qty: fill.quote_volume,
                time,
                fee: fill.maker_fee,
                fee_asset: fee_asset_code(fill.maker_fee_asset, &symbol_config),
                is_maker: true,
                intent_id: order.intent_id,
                client_order_id: order.client_order_id.clone(),
                realized_pnl: Fixed::ZERO,
            });
        }
    }
    if perp {
        replay_perp_trade_pnl(&mut rows);
    }
    Ok(rows)
}

/// Replays perp realized PnL from a flat position over fill rows already in
/// engine event order. This is the historical BFF contract; the ledger's own
/// weighted-entry PnL remains the authority for account views.
fn replay_perp_trade_pnl(rows: &mut [TradeHistoryRow]) {
    let mut position_size = Fixed::ZERO;
    let mut entry_price = Fixed::ZERO;
    for row in rows.iter_mut() {
        let signed = if row.side == OrderSide::Buy {
            row.qty
        } else {
            -row.qty
        };
        let mut realized = Fixed::ZERO;
        if position_size == Fixed::ZERO {
            position_size = signed;
            entry_price = row.price;
        } else if (position_size > Fixed::ZERO) == (signed > Fixed::ZERO) {
            let open = position_size.abs();
            let new_abs = open + row.qty;
            entry_price = if new_abs > Fixed::ZERO {
                (entry_price * open + row.price * row.qty) / new_abs
            } else {
                row.price
            };
            position_size += signed;
        } else {
            let open = position_size.abs();
            let close = if open < row.qty { open } else { row.qty };
            realized = if position_size > Fixed::ZERO {
                (row.price - entry_price) * close
            } else {
                (entry_price - row.price) * close
            };
            if row.qty > open {
                let residual = row.qty - open;
                position_size = if signed > Fixed::ZERO {
                    residual
                } else {
                    -residual
                };
                entry_price = row.price;
            } else if row.qty == open {
                position_size = Fixed::ZERO;
                entry_price = Fixed::ZERO;
            } else {
                position_size += signed;
            }
        }
        row.realized_pnl = realized;
    }
}

async fn trade_history_context(
    backend: &crate::state::EngineBackend,
) -> Result<(String, String, String, u32, u32), ExchangeError> {
    let symbol_config: SymbolConfig = backend.symbol_config().await?;
    let symbol = symbol_name(&backend.id);
    let quote_asset = symbol_config.quote_asset.code.clone();
    let base_asset = symbol_config.base_asset.code.clone();
    let base_id = matchengine_ledger::types::asset_id(&base_asset);
    let quote_id = matchengine_ledger::types::asset_id(&quote_asset);
    Ok((symbol, quote_asset, base_asset, base_id, quote_id))
}

fn trade_rows_from_projection(
    symbol: &str,
    quote_asset: &str,
    base_asset: &str,
    base_id: u32,
    quote_id: u32,
    projected: Vec<crate::history_projection::ProjectedFillRow>,
) -> Vec<TradeHistoryRow> {
    let mut rows = Vec::with_capacity(projected.len());
    for row in projected {
        let fee_asset = if row.fee_asset == base_id {
            base_asset.to_string()
        } else if row.fee_asset == quote_id || row.fee_asset == 0 {
            quote_asset.to_string()
        } else {
            row.fee_asset.to_string()
        };
        rows.push(TradeHistoryRow {
            symbol: symbol.to_string(),
            quote_asset: quote_asset.to_string(),
            trade_id: row.trade_id,
            order_sequence: row.order_sequence,
            side: if row.side_buy {
                OrderSide::Buy
            } else {
                OrderSide::Sell
            },
            price: row.price,
            qty: row.volume,
            quote_qty: row.notional,
            time: row.time_ms,
            fee: row.fee,
            fee_asset,
            is_maker: row.is_maker,
            intent_id: row.order_id,
            client_order_id: row.client_order_id,
            realized_pnl: row.realized_pnl,
        });
    }
    rows
}

fn fill_cursor_from_trade_cursor(cursor: TradeCursor) -> crate::history_projection::FillCursor {
    use crate::history_projection::FillCursor;
    match cursor {
        TradeCursor::TradeOnly { trade_id } => FillCursor::TradeOnly(trade_id),
        TradeCursor::TiedTrade {
            trade_id,
            order_sequence,
        } => FillCursor::TiedTrade {
            trade_id,
            order_sequence,
        },
        TradeCursor::TimeKey {
            time,
            trade_id,
            order_sequence,
        } => FillCursor::TimeKey {
            time,
            trade_id,
            order_sequence,
        },
    }
}

/// Projected trade-history page. Cursor, time, order and row-limit filters run
/// in PostgreSQL; no account-lifetime fill list is materialized in the BFF.
#[allow(clippy::too_many_arguments)]
async fn projected_trade_page(
    backend: &crate::state::EngineBackend,
    perp: bool,
    store: &crate::history_projection::ProjectionHistoryStore,
    stream: &str,
    filter_id: u64,
    user: u64,
    params: &TradeHistoryParams,
    cursor: Option<TradeCursor>,
    limit: usize,
) -> Result<(Vec<TradeHistoryRow>, Option<String>), ExchangeError> {
    let (symbol, quote_asset, base_asset, base_id, quote_id) =
        trade_history_context(backend).await?;
    let projected = store
        .fills_page(crate::history_projection::FillQuery {
            stream,
            perp,
            filter_id,
            user,
            order_sequence: params.order_id,
            from_trade_id: params.from_id,
            start_time: params.start_time,
            end_time: params.end_time,
            cursor: cursor.map(fill_cursor_from_trade_cursor),
            limit: limit.saturating_add(1),
        })
        .await
        .map_err(ExchangeError::from)?;
    let mut rows = trade_rows_from_projection(
        &symbol,
        &quote_asset,
        &base_asset,
        base_id,
        quote_id,
        projected,
    );
    let next_cursor = (rows.len() > limit).then(|| TradeCursor::after(&rows[limit - 1]).to_key());
    rows.truncate(limit);
    Ok((rows, next_cursor))
}

#[allow(clippy::too_many_arguments)]
async fn projected_income_fill_rows(
    backend: &crate::state::EngineBackend,
    store: &crate::history_projection::ProjectionHistoryStore,
    stream: &str,
    filter_id: u64,
    user: u64,
    want_realized: bool,
    want_fee: bool,
    start_time: Option<u64>,
    end_time: Option<u64>,
    cursor: Option<&str>,
    limit: usize,
) -> Result<Vec<TradeHistoryRow>, ExchangeError> {
    let (symbol, quote_asset, base_asset, base_id, quote_id) =
        trade_history_context(backend).await?;
    let projected = store
        .income_fills_page(
            stream,
            true,
            filter_id,
            user,
            want_realized,
            want_fee,
            start_time,
            end_time,
            cursor,
            limit,
        )
        .await
        .map_err(ExchangeError::from)?;
    Ok(trade_rows_from_projection(
        &symbol,
        &quote_asset,
        &base_asset,
        base_id,
        quote_id,
        projected,
    ))
}

#[get("/api/v3/myTrades")]
pub async fn spot_my_trades(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    query: web::Query<TradeHistoryParams>,
) -> HttpResponse {
    let params = query.into_inner();
    let usage = match rate_charge(&app, &request, params.user_id, 10, 0).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match trades_history_inner(&app, params, false).await {
        Ok((rows, next)) => history_values_response(rows, next),
        Err(error) => error.response(),
    };
    finish_rate(usage, response)
}

#[get("/fapi/v1/userTrades")]
pub async fn perp_user_trades(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    query: web::Query<TradeHistoryParams>,
) -> HttpResponse {
    let params = query.into_inner();
    let usage = match rate_charge(&app, &request, params.user_id, 5, 0).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match trades_history_inner(&app, params, true).await {
        Ok((rows, next)) => history_values_response(rows, next),
        Err(error) => error.response(),
    };
    finish_rate(usage, response)
}

/// Opaque trade-history cursor. New responses use a time key
/// (`time:tradeId:orderId`) so paging follows the chronological sort even when
/// trade ids and intake timestamps are interleaved. Legacy numeric and
/// `tradeId:orderId` cursors keep their original trade-id semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TradeCursor {
    TradeOnly {
        trade_id: u64,
    },
    TiedTrade {
        trade_id: u64,
        order_sequence: u64,
    },
    TimeKey {
        time: u64,
        trade_id: u64,
        order_sequence: u64,
    },
}

impl TradeCursor {
    fn parse(value: &str) -> Result<Self, ExchangeError> {
        let invalid = || ExchangeError::new(400, -1130, "Invalid trade cursor.");
        let parse = |part: &str| part.parse::<u64>().map_err(|_| invalid());
        let mut parts = value.split(':');
        let first = parts.next().unwrap_or("");
        match (first, parts.next(), parts.next(), parts.next()) {
            (trade, None, None, None) => Ok(Self::TradeOnly {
                trade_id: parse(trade)?,
            }),
            (trade, Some(order), None, None) => Ok(Self::TiedTrade {
                trade_id: parse(trade)?,
                order_sequence: parse(order)?,
            }),
            (time, Some(trade), Some(order), None) => Ok(Self::TimeKey {
                time: parse(time)?,
                trade_id: parse(trade)?,
                order_sequence: parse(order)?,
            }),
            _ => Err(invalid()),
        }
    }

    fn after(row: &TradeHistoryRow) -> Self {
        Self::TimeKey {
            time: row.time,
            trade_id: row.trade_id,
            order_sequence: row.order_sequence,
        }
    }

    fn to_key(self) -> String {
        match self {
            Self::TradeOnly { trade_id } => trade_id.to_string(),
            Self::TiedTrade {
                trade_id,
                order_sequence,
            } => format!("{trade_id}:{order_sequence}"),
            Self::TimeKey {
                time,
                trade_id,
                order_sequence,
            } => format!("{time}:{trade_id}:{order_sequence}"),
        }
    }

    fn allows(self, row: &TradeHistoryRow) -> bool {
        match self {
            Self::TradeOnly { trade_id } => row.trade_id < trade_id,
            Self::TiedTrade {
                trade_id,
                order_sequence,
            } => (row.trade_id, row.order_sequence) < (trade_id, order_sequence),
            Self::TimeKey {
                time,
                trade_id,
                order_sequence,
            } => (row.time, row.trade_id, row.order_sequence) < (time, trade_id, order_sequence),
        }
    }
}

fn trade_sort_key(row: &TradeHistoryRow) -> (u64, u64, u64) {
    (row.time, row.trade_id, row.order_sequence)
}

fn sort_trade_rows(rows: &mut [TradeHistoryRow]) {
    rows.sort_by_key(|row| std::cmp::Reverse(trade_sort_key(row)));
}

pub(crate) async fn trades_history_inner(
    app: &DemoApp,
    params: TradeHistoryParams,
    perp: bool,
) -> Result<(Vec<serde_json::Value>, Option<String>), ExchangeError> {
    let backend = resolve_exchange_backend(app, &params.symbol, perp)?;
    let user = params.user_id.unwrap_or(0);
    let limit = history_limit(params.limit, 500)?;
    let cursor = params.cursor.clone().or(params.before.clone());
    let cursor = cursor.as_deref().map(TradeCursor::parse).transpose()?;
    let (rows, next_cursor) =
        if let Some((store, stream, filter_id)) = projection_route(app, &backend, perp, user) {
            projected_trade_page(
                &backend, perp, store, stream, filter_id, user, &params, cursor, limit,
            )
            .await?
        } else {
            let rows = collect_trade_rows(&backend, perp, user, params.order_id).await?;
            let mut filtered: Vec<TradeHistoryRow> = rows
                .into_iter()
                .filter(|row| {
                    params
                        .order_id
                        .is_none_or(|order_id| row.order_sequence == order_id)
                        && params.from_id.is_none_or(|from_id| row.trade_id >= from_id)
                        && cursor.is_none_or(|cursor| cursor.allows(row))
                        && params.start_time.is_none_or(|start| row.time >= start)
                        && params.end_time.is_none_or(|end| row.time <= end)
                })
                .collect();
            sort_trade_rows(&mut filtered);
            let next_cursor =
                (filtered.len() > limit).then(|| TradeCursor::after(&filtered[limit - 1]).to_key());
            filtered.truncate(limit);
            (filtered, next_cursor)
        };
    Ok((trade_history_values(rows, perp), next_cursor))
}

fn trade_history_values(rows: Vec<TradeHistoryRow>, perp: bool) -> Vec<serde_json::Value> {
    rows.into_iter()
        .map(|row| {
            if perp {
                serde_json::json!({
                    "symbol": row.symbol,
                    "id": row.trade_id,
                    "tradeId": row.trade_id,
                    "orderId": row.order_sequence,
                    "intentId": row.intent_id.to_string(),
                    "clientOrderId": row.client_order_id.unwrap_or_default(),
                    "side": side_upper(row.side),
                    "buyer": row.side == OrderSide::Buy,
                    "maker": row.is_maker,
                    "price": row.price,
                    "qty": row.qty,
                    "quoteQty": row.quote_qty,
                    "realizedPnl": row.realized_pnl,
                    "commission": row.fee,
                    "commissionAsset": row.fee_asset,
                    "time": row.time,
                    "positionSide": "BOTH",
                    "marginAsset": row.quote_asset,
                })
            } else {
                serde_json::json!({
                    "symbol": row.symbol,
                    "id": row.trade_id,
                    "tradeId": row.trade_id,
                    "orderId": row.order_sequence,
                    "orderListId": ORDER_LIST_ID,
                    "intentId": row.intent_id.to_string(),
                    "clientOrderId": row.client_order_id.unwrap_or_default(),
                    "price": row.price,
                    "qty": row.qty,
                    "quoteQty": row.quote_qty,
                    "commission": row.fee,
                    "commissionAsset": row.fee_asset,
                    "time": row.time,
                    "isBuyer": row.side == OrderSide::Buy,
                    "isMaker": row.is_maker,
                    "isBestMatch": true,
                })
            }
        })
        .collect()
}

#[get("/fapi/v1/income")]
pub async fn perp_income(
    app: web::Data<DemoApp>,
    request: actix_web::HttpRequest,
    query: web::Query<IncomeParams>,
) -> HttpResponse {
    let params = query.into_inner();
    let usage = match rate_charge(&app, &request, params.user_id, 5, 0).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match income_inner(&app, params).await {
        Ok((rows, next_cursor)) => {
            let mut response = HttpResponse::Ok();
            if let Some(next) = next_cursor {
                response.insert_header(("X-Next-Cursor", next));
                response.insert_header(("X-Has-More", "true"));
            } else {
                response.insert_header(("X-Has-More", "false"));
            }
            response.json(rows)
        }
        Err(error) => error.response(),
    };
    finish_rate(usage, response)
}

#[allow(clippy::too_many_arguments)]
fn transfer_income_row(
    symbol: &str,
    quote_id: u32,
    base_id: u32,
    quote_code: &str,
    base_code: &str,
    transfer_id: u128,
    asset_id: u32,
    amount: Fixed,
    withdraw: bool,
    state: &str,
    reason: &str,
    created_ms: u64,
) -> (serde_json::Value, String) {
    let asset = if asset_id == quote_id {
        quote_code.to_string()
    } else if asset_id == base_id {
        base_code.to_string()
    } else {
        asset_id.to_string()
    };
    let signed = if withdraw { -amount } else { amount };
    let value = serde_json::json!({
        "symbol": symbol,
        "incomeType": "TRANSFER",
        "income": signed,
        "asset": asset,
        "time": created_ms,
        "transactionId": transfer_id.to_string(),
        "info": state,
        "reason": reason,
    });
    (value, format!("{created_ms}:{transfer_id}"))
}

#[derive(Debug, Clone, Copy)]
struct FillIncomeWants {
    realized: bool,
    fee: bool,
}

/// Which fill-derived income rows the requested `incomeType` filter can
/// contain. The SQL query only selects fills that actually produce one of
/// them, so every returned fill contributes to the page.
fn income_fill_wants(types: Option<&[String]>) -> FillIncomeWants {
    match types {
        Some(types) if !types.is_empty() => FillIncomeWants {
            realized: types.iter().any(|kind| kind == "REALIZED_PNL"),
            fee: types.iter().any(|kind| kind == "COMMISSION"),
        },
        _ => FillIncomeWants {
            realized: true,
            fee: true,
        },
    }
}

pub(crate) async fn income_inner(
    app: &DemoApp,
    params: IncomeParams,
) -> Result<(Vec<serde_json::Value>, Option<String>), ExchangeError> {
    let backends: Vec<std::sync::Arc<crate::state::EngineBackend>> = match params.symbol.as_deref()
    {
        Some(symbol) => vec![perp_backend_by_symbol(app, symbol)?],
        None => app
            .targets()
            .into_iter()
            .filter(|backend| backend.product == crate::freeze::Product::Perpetual)
            .collect(),
    };
    let user = params.user_id.unwrap_or(0);
    let limit = history_limit(params.limit, 100)?;
    let wanted_types: Option<Vec<String>> = params.income_type.as_deref().map(|raw| {
        raw.split(',')
            .map(|part| part.trim().to_ascii_uppercase())
            .filter(|part| !part.is_empty())
            .collect()
    });
    let fill_wants = income_fill_wants(wanted_types.as_deref());
    let cursor_value = params.cursor.clone().or(params.before.clone());
    let mut rows: Vec<(serde_json::Value, String)> = Vec::new();
    let mut seen_transfers = std::collections::HashSet::new();
    for backend in backends {
        let route = projection_route(app, &backend, true, user);
        let filled = if let Some((store, stream, filter_id)) = route {
            projected_income_fill_rows(
                &backend,
                store,
                stream,
                filter_id,
                user,
                fill_wants.realized,
                fill_wants.fee,
                params.start_time,
                params.end_time,
                cursor_value.as_deref(),
                limit.saturating_add(1),
            )
            .await?
        } else {
            collect_trade_rows(&backend, true, user, None).await?
        };
        for row in filled {
            if row.realized_pnl != Fixed::ZERO {
                let value = serde_json::json!({
                    "symbol": row.symbol,
                    "incomeType": "REALIZED_PNL",
                    "income": row.realized_pnl,
                    "asset": row.quote_asset,
                    "time": row.time,
                    "tradeId": row.trade_id,
                    "orderId": row.order_sequence,
                    "intentId": row.intent_id.to_string(),
                    "info": "fill",
                });
                rows.push((value, format!("{}:{:020}", row.time, row.trade_id)));
            }
            if row.fee != Fixed::ZERO {
                let value = serde_json::json!({
                    "symbol": row.symbol,
                    "incomeType": "COMMISSION",
                    "income": -row.fee,
                    "asset": row.fee_asset,
                    "time": row.time,
                    "tradeId": row.trade_id,
                    "orderId": row.order_sequence,
                    "intentId": row.intent_id.to_string(),
                    "info": "fill",
                });
                rows.push((value, format!("{}:{:020}", row.time, row.trade_id)));
            }
        }
        if let Some(perp) = backend.perp() {
            let symbol_config = backend.symbol_config().await?;
            let quote_id = matchengine_ledger::types::asset_id(&symbol_config.quote_asset.code);
            let base_id = matchengine_ledger::types::asset_id(&symbol_config.base_asset.code);
            let quote_code = symbol_config.quote_asset.code.clone();
            let base_code = symbol_config.base_asset.code.clone();
            let symbol = symbol_name(&backend.id);
            if let Some((store, stream, _)) = route {
                let transfers = store
                    .completed_transfers(stream, user, 4_096)
                    .await
                    .map_err(ExchangeError::from)?;
                for transfer in transfers {
                    if !seen_transfers.insert(transfer.transfer_id) {
                        continue;
                    }
                    let (value, key) = transfer_income_row(
                        &symbol,
                        quote_id,
                        base_id,
                        &quote_code,
                        &base_code,
                        transfer.transfer_id,
                        transfer.asset_id,
                        transfer.amount,
                        transfer.direction == "withdraw",
                        &transfer.state,
                        &transfer.reason,
                        transfer.created_ms,
                    );
                    rows.push((value, key));
                }
            } else if let Ok(transfers) = perp.bridge_transfers_for_user(user, 4_096).await {
                for transfer in transfers {
                    if transfer.state != matchengine_perp_ledger::types::BridgeState::Complete {
                        continue;
                    }
                    if !seen_transfers.insert(transfer.transfer_id) {
                        continue;
                    }
                    let (value, key) = transfer_income_row(
                        &symbol,
                        quote_id,
                        base_id,
                        &quote_code,
                        &base_code,
                        transfer.transfer_id,
                        transfer.asset,
                        transfer.amount,
                        transfer.direction
                            == matchengine_perp_ledger::types::BridgeDirection::Withdraw,
                        transfer.state.as_str(),
                        &transfer.reason,
                        transfer.created_ms,
                    );
                    rows.push((value, key));
                }
            }
        }
    }
    rows.retain(|(value, key)| {
        let income_type = value["incomeType"].as_str().unwrap_or_default();
        let time = value["time"].as_u64().unwrap_or(0);
        wanted_types.as_ref().is_none_or(|types| {
            types.is_empty() || types.iter().any(|wanted| wanted == income_type)
        }) && params.start_time.is_none_or(|start| time >= start)
            && params.end_time.is_none_or(|end| time <= end)
            && cursor_value
                .as_deref()
                .is_none_or(|cursor| key.as_str() < cursor)
    });
    rows.sort_by(|left, right| right.1.cmp(&left.1));
    let has_more = rows.len() > limit;
    let next_cursor = if has_more {
        rows.get(limit.saturating_sub(1))
            .map(|(_, key)| key.clone())
    } else {
        None
    };
    rows.truncate(limit);
    Ok((
        rows.into_iter().map(|(value, _)| value).collect(),
        next_cursor,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use actix_web::App;
    use actix_web::test as actix_test;

    use crate::state::OrderEntryMode;
    use crate::state::TargetSpec;

    #[test]
    fn executed_quote_includes_both_sides_and_fills_before_repricing() {
        let order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(105),
            Fixed::from_units(3),
            12,
        );
        let mut row = exchange_order_from_engine("btcusdt", &order);
        row.executed_qty = Fixed::from_units(2);
        let mut first = MatchEvent::for_cancel(1, &order);
        first.kind = MatchEventKind::Fill;
        first.order_sequence = 10;
        first.price = Fixed::from_units(100);
        first.volume = Fixed::from_units(1);
        first.quote_volume = first.price;
        let mut amend = MatchEvent::for_cancel(2, &order);
        amend.kind = MatchEventKind::Amended;
        amend.previous_sequence = Some(10);
        let mut last = first;
        last.order_sequence = 13;
        last.counterparty_sequence = Some(12);
        last.price = Fixed::from_units(105);
        last.quote_volume = last.price;
        project_spot_quotes(std::slice::from_mut(&mut row), &[first, amend, last]);
        assert_eq!(row.cummulative_quote_qty, Fixed::from_units(205));
        project_spot_quotes(std::slice::from_mut(&mut row), &[amend, last]);
        assert_eq!(row.cummulative_quote_qty, Fixed::from_units(-1));
    }

    #[test]
    fn fixed_decimal_places_derives_lot_and_tick_precision() {
        assert_eq!(
            fixed_decimal_places(Fixed::from_units(1) / Fixed::from_units(100)),
            2
        );
        assert_eq!(
            fixed_decimal_places(Fixed::from_units(1) / Fixed::from_units(10_000)),
            4
        );
        assert_eq!(fixed_decimal_places(Fixed::from_units(1)), 0);
    }

    #[test]
    fn side_and_symbol_helpers_are_case_insensitive() {
        assert_eq!(OrderSide::Buy, parse_side("buy").unwrap());
        assert_eq!(OrderSide::Sell, parse_side("SELL").unwrap());
        assert!(parse_side("hold").is_err());
        assert_eq!("BTCUSDT", symbol_name("btcusdt"));
    }

    #[test]
    fn order_types_map_to_the_engine_shape() {
        let mut order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(1),
            7,
        );
        order.post_only = true;
        assert_eq!("LIMIT_MAKER", exchange_order_type_from_order(&order));
        order.post_only = false;
        order.stop_price = Fixed::from_units(90);
        assert_eq!("STOP_LOSS_LIMIT", exchange_order_type_from_order(&order));
        order.live = OrderType::Market;
        assert_eq!("STOP_LOSS", exchange_order_type_from_order(&order));
        order.stop_price = Fixed::ZERO;
        order.live = OrderType::Market;
        assert_eq!("MARKET", exchange_order_type_from_order(&order));
    }

    #[test]
    fn trade_cursor_accepts_legacy_tied_and_time_positions() {
        assert_eq!(
            TradeCursor::parse("15").unwrap(),
            TradeCursor::TradeOnly { trade_id: 15 }
        );
        assert_eq!(
            TradeCursor::parse("15:12").unwrap(),
            TradeCursor::TiedTrade {
                trade_id: 15,
                order_sequence: 12
            }
        );
        assert_eq!(
            TradeCursor::parse("1700000000000:15:12").unwrap(),
            TradeCursor::TimeKey {
                time: 1_700_000_000_000,
                trade_id: 15,
                order_sequence: 12
            }
        );
        for bad in ["", "15:", ":1", "1:2:3:4", "a", "-1"] {
            assert!(TradeCursor::parse(bad).is_err());
        }
    }

    fn test_trade_row(
        time: u64,
        trade_id: u64,
        order_sequence: u64,
        client_order_id: &str,
    ) -> TradeHistoryRow {
        TradeHistoryRow {
            symbol: "BTCUSDT".to_string(),
            quote_asset: "USDT".to_string(),
            trade_id,
            order_sequence,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            qty: Fixed::from_units(1),
            quote_qty: Fixed::from_units(100),
            time,
            fee: Fixed::ZERO,
            fee_asset: "USDT".to_string(),
            is_maker: false,
            intent_id: u128::from(order_sequence),
            client_order_id: Some(client_order_id.to_string()),
            realized_pnl: Fixed::ZERO,
        }
    }

    #[test]
    fn trade_history_sorts_mixed_timestamps_and_pages_by_time_cursor() {
        // Trade 20 has a newer trade id but an older intake timestamp than
        // trade 5, mirroring concurrent intents whose timestamps are stamped
        // before the Raft log commits them.
        let mut rows = vec![
            test_trade_row(100, 20, 1, "old-time-early-order"),
            test_trade_row(300, 5, 2, "newer-time"),
            test_trade_row(200, 7, 4, "middle-time"),
            test_trade_row(100, 20, 2, "old-time-late-order"),
        ];
        sort_trade_rows(&mut rows);
        let ordered: Vec<_> = rows
            .iter()
            .map(|row| (row.time, row.trade_id, row.order_sequence))
            .collect();
        assert_eq!(
            ordered,
            vec![(300, 5, 2), (200, 7, 4), (100, 20, 2), (100, 20, 1)]
        );

        let cursor = TradeCursor::after(&rows[1]);
        assert_eq!(cursor.to_key(), "200:7:4");
        assert_eq!(cursor, TradeCursor::parse("200:7:4").unwrap());
        let after: Vec<_> = rows
            .iter()
            .filter(|row| cursor.allows(row))
            .map(|row| row.client_order_id.as_deref().unwrap())
            .collect();
        assert_eq!(after, vec!["old-time-late-order", "old-time-early-order"]);

        // Legacy cursors retain their trade-id semantics.
        let legacy = TradeCursor::parse("20").unwrap();
        assert!(
            rows.iter()
                .filter(|row| legacy.allows(row))
                .all(|row| row.trade_id < 20)
        );
        let tied = TradeCursor::parse("20:2").unwrap();
        let tied_after: Vec<_> = rows
            .iter()
            .filter(|row| tied.allows(row))
            .map(|row| (row.trade_id, row.order_sequence))
            .collect();
        assert_eq!(tied_after, vec![(5, 2), (7, 4), (20, 1)]);
    }

    #[test]
    fn status_mapping_matches_exchange_labels() {
        assert_eq!("NEW", crate::state::lifecycle_status("open", false, false));
        assert_eq!(
            "PARTIALLY_FILLED",
            crate::state::lifecycle_status("partially_filled", false, false)
        );
        assert_eq!(
            "CANCELED",
            crate::state::lifecycle_status("cancelled", false, false)
        );
        assert_eq!(
            "REJECTED",
            crate::state::lifecycle_status("rejected", false, false)
        );
        assert_eq!(
            "EXPIRED",
            crate::state::lifecycle_status("expired", false, false)
        );
        assert_eq!(
            "PENDING_CANCEL",
            crate::state::lifecycle_status("open", true, false)
        );
        assert_eq!(
            "PENDING_AMEND",
            crate::state::lifecycle_status("open", false, true)
        );
        assert_eq!(
            "PENDING_NEW",
            crate::state::lifecycle_status("pending_submit", false, false)
        );
        for terminal in ["FILLED", "CANCELED", "CANCELLED", "REJECTED", "EXPIRED"] {
            assert!(crate::state::terminal_exchange_status(terminal));
        }
        for open in [
            "NEW",
            "PARTIALLY_FILLED",
            "PENDING_CANCEL",
            "PENDING_AMEND",
            "PENDING_NEW",
        ] {
            assert!(!crate::state::terminal_exchange_status(open));
        }
    }

    #[test]
    fn client_order_ids_are_opaque_but_safe() {
        assert!(validate_client_order_id("web-1").is_ok());
        assert!(validate_client_order_id("bad id").is_err());
        assert!(validate_client_order_id("").is_err());
    }

    #[test]
    fn position_risk_rows_project_liquidation_and_adl_fields() {
        use matchengine_perp_ledger::types::MarkPoint;
        use matchengine_perp_ledger::types::Position;
        use matchengine_perp_ledger::types::PositionRisk;
        use matchengine_perp_ledger::types::PositionView;
        use matchengine_perp_ledger::types::UserStateView;
        let position = Position {
            user: 7,
            instrument: 1,
            size: Fixed::from_units(1),
            entry_price: Fixed::from_units(100),
            margin: Fixed::from_units(10),
            realized_pnl: Fixed::ZERO,
            funding_index: Fixed::ZERO,
            liquidation_price: Fixed::from_units(90),
            state: matchengine_perp_ledger::types::PositionState::Open,
            opened_seq: 1,
            updated_seq: 2,
        };
        let risk = PositionRisk {
            user: 7,
            instrument: 1,
            size: Fixed::from_units(1),
            entry_price: Fixed::from_units(100),
            margin: Fixed::from_units(10),
            mark: Fixed::from_units(105),
            equity: Fixed::from_units(15),
            unrealized_pnl: Fixed::from_units(5),
            maintenance_margin: Fixed::from_units(5),
            health: Fixed::from_units(3),
            liquidation_price: Fixed::from_units(91),
            adl_rank: Fixed::from_units(2),
        };
        let view = UserStateView {
            user: 7,
            asset: 1,
            instrument: 1,
            account: matchengine_perp_ledger::types::AccountView {
                available: Fixed::from_units(990),
                held: Fixed::from_units(10),
                seq: 2,
            },
            positions: vec![PositionView {
                position,
                mark: Some(MarkPoint {
                    index: Fixed::from_units(104),
                    mark: Fixed::from_units(105),
                    timestamp_ms: 1,
                }),
            }],
            conditionals: Vec::new(),
            transfers: Vec::new(),
            mark: Some(MarkPoint {
                index: Fixed::from_units(104),
                mark: Fixed::from_units(105),
                timestamp_ms: 1,
            }),
            instrument_risk: None,
            account_risk: Some(risk),
            seq: 2,
        };
        let rows = position_risk_rows("BTCUSDT", "USDT", &view);
        let row = &rows.as_array().unwrap()[0];
        assert_eq!("BTCUSDT", row["symbol"]);
        assert_eq!("1", row["positionAmt"]);
        assert_eq!("100", row["entryPrice"]);
        assert_eq!("105", row["markPrice"]);
        assert_eq!("5", row["unRealizedProfit"]);
        assert_eq!("91", row["liquidationPrice"]);
        assert_eq!("2", row["adlRank"]);
        assert_eq!("5", row["maintenanceMargin"]);
        assert_eq!("USDT", row["marginAsset"]);
    }

    #[test]
    fn api_errors_use_exchange_codes() {
        let error = ExchangeError::from(ApiError::bad_request("Invalid symbol."));
        assert_eq!(-1100, error.code);
        assert_eq!(400, error.status.as_u16());

        let error =
            ExchangeError::from(ApiError::conflict("ledger_rejected", "insufficient_funds"));
        assert_eq!(-2010, error.code);
        assert!(error.msg.contains("insufficient balance"), "{}", error.msg);

        // #63i: ambiguous timeout keeps 504/-1007/timeout/retryable and never
        // reports REJECTED.
        let timeout = ExchangeError::from(ApiError::new(
            StatusCode::GATEWAY_TIMEOUT,
            "timeout",
            "engine read timed out",
        ));
        assert_eq!(504, timeout.status.as_u16());
        assert_eq!(-1007, timeout.code);
        assert_eq!("timeout", timeout.kind);
        assert!(!timeout.msg.to_uppercase().contains("REJECTED"));
    }

    #[actix_web::test]
    async fn unknown_symbol_uses_the_borrowed_error_shape() {
        let targets = vec![TargetSpec {
            id: "btcusdt".to_string(),
            label: "BTC/USDT".to_string(),
            engine: "127.0.0.1:1".to_string(),
            engine_id: 1,
            product: crate::freeze::Product::Spot,
            phase: String::new(),
            chain_revision: 0,
            group: String::new(),
            engine_members: Vec::new(),
            ledger_addr: None,
            ledger_target: None,
            perp_ledger_addr: None,
            perp_instrument: None,
            perp_target: None,
            perp_mark_addr: None,
            delivery_ledger_addr: None,
            delivery_ledger_shards: Vec::new(),
            delivery_contract: None,
            delivery_target: None,
            delivery_mark_addr: None,
            delivery_expiry_ts: None,
            delivery_last_trade_ts: None,
            delivery_settlement_ts: None,
            delivery_contract_type: None,
            delivery_display_alias: None,
            delivery_multiplier: None,
            options_ledger_addr: None,
            options_contract: None,
            options_target: None,
            options_pricer_addr: None,
            market_data_addr: None,
            market_data_symbol: None,
            options_underlying: None,
            options_expiry_ts: None,
            options_strike: None,
            options_right: None,
            options_multiplier: None,
            options_last_trade_ts: None,
            options_settlement_ts: None,
            options_cutoff_time: None,
            price_decimals: None,
            price_tick: None,
            quantity_decimals: None,
            quantity_step: None,
            quote_decimals: None,
            order_entry: Some(OrderEntryMode::Inline),
            ledger_shards: Vec::new(),
            perp_ledger_shards: Vec::new(),
            projection_stream: None,
            perp_projection_stream: None,

            market_hours: None,
        }];
        let app = web::Data::new(DemoApp::new_with_config(
            targets,
            OrderEntryMode::Auto,
            Duration::from_millis(100),
        ));
        let service = actix_test::init_service(
            App::new()
                .app_data(app)
                .service(place_order)
                .service(server_time),
        )
        .await;

        let request = actix_test::TestRequest::post()
            .uri("/api/v3/order")
            .set_form(vec![
                ("symbol", "NOPE"),
                ("side", "BUY"),
                ("type", "LIMIT"),
                ("quantity", "1"),
                ("price", "100"),
            ])
            .to_request();
        let response = actix_test::call_service(&service, request).await;
        assert_eq!(400, response.status());
        let body: serde_json::Value = actix_test::read_body_json(response).await;
        assert_eq!(-1121, body["code"]);
        assert!(body["msg"].as_str().unwrap().contains("Invalid symbol"));

        let response = actix_test::call_service(
            &service,
            actix_test::TestRequest::get()
                .uri("/api/v3/time")
                .to_request(),
        )
        .await;
        assert_eq!(200, response.status());
        let body: serde_json::Value = actix_test::read_body_json(response).await;
        assert!(body["serverTime"].as_u64().is_some());
    }
    #[test]
    fn projected_orders_map_to_exchange_orders_for_both_products() {
        let row = ProjectedOrderRow {
            order_id: 42,
            side_buy: true,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(2),
            filled_volume: Fixed::from_units(1),
            filled_notional: Some(Fixed::from_units(95)),
            state: "open".to_string(),
            cancel_pending: true,
            pending_amend: false,
            engine_sequence: Some(7),
            client_order_id: Some("cid-7".to_string()),
            engine_timestamp: 1_700_000_000_123,
            order_kind: 1,
            post_only: false,
            time_in_force: "IOC".to_string(),
            stop_price: Fixed::from_units(90),
            display_volume: Fixed::from_units(1),
            volume_unit: 1,
            requested_volume: Fixed::from_units(200),
            created_seq: 3,
        };
        let spot = exchange_order_from_projection("btcusdt", &row, false);
        assert_eq!(spot.symbol, "BTCUSDT");
        assert_eq!(spot.order_id, 7);
        assert_eq!(spot.client_order_id, "cid-7");
        assert_eq!(spot.status, "PENDING_CANCEL");
        assert_eq!(spot.order_type, "STOP_LOSS");
        assert_eq!(spot.time_in_force, "IOC");
        assert_eq!(spot.side, "BUY");
        assert_eq!(spot.time, 1_700_000_000_123);
        assert_eq!(spot.cummulative_quote_qty, Fixed::from_units(95));
        assert_eq!(spot.orig_quote_order_qty, Fixed::from_units(200));
        assert!(spot.is_working);
        assert_eq!(spot.intent_id.as_deref(), Some("42"));
        let perp = exchange_order_from_projection("btcusdt", &row, true);
        assert_eq!(perp.cummulative_quote_qty, Fixed::from_units(100));
        assert_eq!(perp.order_type, "STOP_LOSS");

        let mut limit = row.clone();
        limit.order_kind = 0;
        limit.stop_price = Fixed::ZERO;
        limit.post_only = false;
        limit.filled_notional = None;
        limit.state = "filled".to_string();
        limit.cancel_pending = false;
        assert_eq!(projected_order_type(&limit), "LIMIT");
        let filled = exchange_order_from_projection("btcusdt", &limit, false);
        assert_eq!(filled.status, "FILLED");
        assert!(!filled.is_working);
        assert_eq!(filled.cummulative_quote_qty, Fixed::from_units(100));
        limit.post_only = true;
        assert_eq!(projected_order_type(&limit), "LIMIT_MAKER");
        limit.post_only = false;
        limit.order_kind = 1;
        assert_eq!(projected_order_type(&limit), "MARKET");
    }

    #[test]
    fn transfer_income_rows_sign_deposits_and_withdrawals() {
        let (value, key) = transfer_income_row(
            "BTCUSDT",
            12,
            11,
            "USDT",
            "BTC",
            99,
            12,
            Fixed::from_units(25),
            false,
            "complete",
            "",
            1_700_000_000_000,
        );
        assert_eq!(value["incomeType"], "TRANSFER");
        assert_eq!(value["income"], "25");
        assert_eq!(value["asset"], "USDT");
        assert_eq!(value["transactionId"], "99");
        assert_eq!(key, "1700000000000:99");
        let (value, _) = transfer_income_row(
            "BTCUSDT",
            12,
            11,
            "USDT",
            "BTC",
            100,
            11,
            Fixed::from_units(2),
            true,
            "complete",
            "reason",
            1,
        );
        assert_eq!(value["income"], "-2");
        assert_eq!(value["asset"], "BTC");
        assert_eq!(value["reason"], "reason");
        let (value, _) = transfer_income_row(
            "BTCUSDT",
            12,
            11,
            "USDT",
            "BTC",
            101,
            77,
            Fixed::from_units(1),
            false,
            "complete",
            "",
            1,
        );
        assert_eq!(value["asset"], "77");
    }

    #[test]
    fn income_fill_wants_maps_requested_income_types() {
        assert_eq!(
            (
                income_fill_wants(None).realized,
                income_fill_wants(None).fee
            ),
            (true, true)
        );
        assert_eq!(
            (
                income_fill_wants(Some(&[])).realized,
                income_fill_wants(Some(&[])).fee
            ),
            (true, true)
        );
        let realized = vec!["REALIZED_PNL".to_string()];
        assert_eq!(
            (
                income_fill_wants(Some(&realized)).realized,
                income_fill_wants(Some(&realized)).fee
            ),
            (true, false)
        );
        let commission = vec!["COMMISSION".to_string()];
        assert_eq!(
            (
                income_fill_wants(Some(&commission)).realized,
                income_fill_wants(Some(&commission)).fee
            ),
            (false, true)
        );
        let transfer = vec!["TRANSFER".to_string()];
        assert_eq!(
            (
                income_fill_wants(Some(&transfer)).realized,
                income_fill_wants(Some(&transfer)).fee
            ),
            (false, false)
        );
    }

    #[test]
    fn projected_trade_rows_use_the_stored_realized_pnl() {
        let row = crate::history_projection::ProjectedFillRow {
            order_id: 42,
            order_sequence: 10,
            client_order_id: Some("cid".to_string()),
            side_buy: true,
            is_maker: false,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::from_units(100),
            fee: Fixed::from_units(1),
            fee_asset: 12,
            time_ms: 1_700_000_000_000,
            trade_id: 7_000,
            realized_pnl: Fixed::from_units(5),
        };
        let rows = trade_rows_from_projection("BTCUSDT", "USDT", "BTC", 11, 12, vec![row]);
        assert_eq!(rows.len(), 1);
        // One opening buy would replay to zero PnL; the projected row carries
        // the ledger-authoritative realized value instead.
        assert_eq!(rows[0].realized_pnl, Fixed::from_units(5));
        assert_eq!(rows[0].fee_asset, "USDT");
        assert_eq!(rows[0].client_order_id.as_deref(), Some("cid"));
        assert_eq!(rows[0].intent_id, 42);

        let cursor = fill_cursor_from_trade_cursor(TradeCursor::TimeKey {
            time: 1_700_000_000_000,
            trade_id: 7_000,
            order_sequence: 10,
        });
        assert_eq!(
            cursor,
            crate::history_projection::FillCursor::TimeKey {
                time: 1_700_000_000_000,
                trade_id: 7_000,
                order_sequence: 10,
            }
        );
    }
}
