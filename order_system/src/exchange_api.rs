//! Borrowed Binance-style spot REST shape for the demo order BFF.
//!
//! We do not call Binance, use Binance credentials, or depend on a Binance
//! client: this module only reuses the public parameter and response
//! conventions of `/api/v3/*` and maps them onto the local ledger/engine path.
//!
//! The demo is unsigned: `X-MBX-APIKEY`, `timestamp`, `recvWindow` and
//! `signature` are accepted but not checked. The account is selected with the
//! extension parameter `userId` (default 0). All mutations go through the same
//! ledger-only path as `/demo/api/*`.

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
use matchengine_raft::order_book::FeeAsset;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::order_book::OrderType;
use matchengine_raft::order_book::SymbolConfig;
use matchengine_raft::order_book::TimeInForce;
use matchengine_raft::order_book::VolumeUnit;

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
    pub good_till_date: Option<u64>,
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
    pub data: Option<serde_json::Value>,
}

#[derive(Serialize)]
struct ExchangeErrorBody {
    code: i64,
    msg: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<serde_json::Value>,
}

impl ExchangeError {
    fn new(status: u16, code: i64, msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            code,
            msg: msg.into(),
            data: None,
        }
    }

    fn with_data(mut self, data: serde_json::Value) -> Self {
        self.data = Some(data);
        self
    }

    fn response(self) -> HttpResponse {
        // The borrowed API returns its error object with a non-2xx status; the
        // demo keeps that shape for every failure.
        HttpResponse::build(self.status).json(ExchangeErrorBody {
            code: self.code,
            msg: self.msg,
            data: self.data,
        })
    }
}

impl From<ApiError> for ExchangeError {
    fn from(error: ApiError) -> Self {
        let kind = if error.kind == "ledger_rejected" {
            error.message.clone()
        } else {
            error.kind.to_string()
        };
        let message = error.message;
        let (status, code, msg) = match kind.as_str() {
            "insufficient_funds" | "insufficient_hold" => (
                400,
                -2010,
                "Account has insufficient balance for requested action.".to_string(),
            ),
            "target_closed" => (400, -2010, "Market is closed.".to_string()),
            "duplicate_client_key" | "order_already_exists" | "hold_already_exists" => {
                (400, -2010, "Duplicate order id.".to_string())
            }
            "order_not_found" | "hold_not_found" => (400, -2011, "Unknown order sent.".to_string()),
            "not_order_owner" => (
                400,
                -2010,
                "Order does not belong to this account.".to_string(),
            ),
            "invalid_symbol" => (400, -1121, "Invalid symbol.".to_string()),
            "not_configured" => (400, -1121, "Invalid symbol.".to_string()),
            "bad_request" => (400, -1100, message),
            "conflict" => (400, -2010, message),
            "admission" => (429, -1003, "Too many requests.".to_string()),
            "unavailable" | "transport" => (
                503,
                -1001,
                "Internal error; unable to process your request. Please try again.".to_string(),
            ),
            "decode" => (502, -1001, message),
            _ => (500, -1000, message),
        };
        Self::new(status, code, msg)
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
    /// BFF target id; the terminal uses it instead of the uppercase Binance
    /// symbol so `/demo/api/state` and the ledger routes keep their lowercase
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

#[post("/api/v3/order")]
pub async fn place_order(app: web::Data<DemoApp>, form: web::Form<PlaceParams>) -> HttpResponse {
    match place_inner(&app, form.into_inner()).await {
        Ok(order) => HttpResponse::Ok().json(order),
        Err(error) => error.response(),
    }
}

#[delete("/api/v3/order")]
pub async fn cancel_order(
    app: web::Data<DemoApp>,
    query: web::Query<CancelParams>,
) -> HttpResponse {
    match cancel_inner(&app, query.into_inner()).await {
        Ok(order) => HttpResponse::Ok().json(order),
        Err(error) => error.response(),
    }
}

#[get("/api/v3/order")]
pub async fn query_order(
    app: web::Data<DemoApp>,
    query: web::Query<QueryOrderParams>,
) -> HttpResponse {
    match query_order_inner(&app, query.into_inner()).await {
        Ok(order) => HttpResponse::Ok().json(order),
        Err(error) => error.response(),
    }
}

#[get("/api/v3/openOrders")]
pub async fn open_orders(
    app: web::Data<DemoApp>,
    query: web::Query<OpenOrdersParams>,
) -> HttpResponse {
    match open_orders_inner(&app, query.into_inner()).await {
        Ok(orders) => HttpResponse::Ok().json(orders),
        Err(error) => error.response(),
    }
}

#[get("/api/v3/account")]
pub async fn account(app: web::Data<DemoApp>, query: web::Query<AccountParams>) -> HttpResponse {
    match account_inner(&app, query.into_inner()).await {
        Ok(account) => HttpResponse::Ok().json(account),
        Err(error) => error.response(),
    }
}

#[get("/api/v3/exchangeInfo")]
pub async fn exchange_info(app: web::Data<DemoApp>) -> HttpResponse {
    match exchange_info_inner(&app).await {
        Ok(info) => HttpResponse::Ok().json(info),
        Err(error) => error.response(),
    }
}

/// Binance USDⓈ-M futures discovery. The lab BFF serves the public subset the
/// terminal needs (symbols, contract type, status, filters and the BFF target
/// extensions); the order/account surface remains `/demo/api/*`.
#[get("/fapi/v1/exchangeInfo")]
pub async fn perp_exchange_info(app: web::Data<DemoApp>) -> HttpResponse {
    match perp_exchange_info_inner(&app).await {
        Ok(info) => HttpResponse::Ok().json(info),
        Err(error) => error.response(),
    }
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
    let mut symbols = Vec::new();
    for backend in app.targets() {
        if backend.product != crate::freeze::Product::Perpetual {
            continue;
        }
        let config = backend.symbol_config().await?;
        let info = backend.info();
        // Symbol-level precision projected from the LiveContract billboard via
        // the target file, falling back to the replicated engine config.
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
        let phase = info.phase.trim().to_ascii_lowercase();
        let trading = phase.is_empty()
            || matches!(
                phase.as_str(),
                "trading" | "listed" | "ready" | "feed_pending"
            );
        symbols.push(serde_json::json!({
            "symbol": symbol_name(&info.id),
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
            "quoteDecimals": config.quote_asset.decimals,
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
            "targetId": info.id,
            "label": info.label,
            "phase": info.phase,
            "chainRevision": info.chain_revision,
            "group": info.group,
            "marketData": info.market_data,
            "marketDataSymbol": info.market_data_symbol,
            "ledger": info.perp_ledger,
            "instrument": info.perp_instrument,
            "perpTarget": info.perp_target,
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
pub async fn server_time() -> HttpResponse {
    HttpResponse::Ok().json(serde_json::json!({ "serverTime": now_ms() }))
}

pub(crate) async fn place_inner(
    app: &DemoApp,
    params: PlaceParams,
) -> Result<ExchangeOrder, ExchangeError> {
    let backend = app.backend_by_symbol(&params.symbol)?;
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
        wait_ms: None,
    };
    let outcome = app.place(ticket).await?;
    match outcome {
        PlaceOutcome::Accepted(result) => {
            if result.state.as_deref() == Some("rejected") || result.error.is_some() {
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
            let mut executed = Fixed::ZERO;
            let mut quote = Fixed::ZERO;
            let mut fills = Vec::new();
            for event in &result.events {
                if event.kind != MatchEventKind::Fill || event.order_sequence != sequence {
                    continue;
                }
                executed = executed.saturating_add(event.volume);
                quote = quote.saturating_add(event.quote_volume);
                if params.new_order_resp_type.as_deref() == Some("FULL") {
                    fills.push(fill_from_event(event, &symbol));
                }
            }
            let orig_qty = if volume_unit == VolumeUnit::Base {
                volume
            } else {
                executed
            };
            Ok(ExchangeOrder {
                symbol: symbol_name(&backend.id),
                order_id: sequence,
                order_list_id: ORDER_LIST_ID,
                client_order_id,
                orig_client_order_id: None,
                transact_time: now_ms(),
                price: price.unwrap_or(Fixed::ZERO),
                orig_qty,
                executed_qty: executed,
                cummulative_quote_qty: quote,
                status: result
                    .state
                    .clone()
                    .map(|state| exchange_status_from_str(&state))
                    .unwrap_or_else(|| "NEW".to_string()),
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
                    result.state.as_deref(),
                    Some("open") | Some("partially_filled")
                ),
                working_time: now_ms(),
                self_trade_prevention_mode: "NONE".to_string(),
                orig_quote_order_qty: if volume_unit == VolumeUnit::Quote {
                    volume
                } else {
                    Fixed::ZERO
                },
                fills: (params.new_order_resp_type.as_deref() == Some("FULL")).then_some(fills),
            })
        }
        PlaceOutcome::Pending(pending) => Err(ExchangeError::new(
            503,
            -1001,
            "Order submission is still pending; retry with the same newClientOrderId.",
        )
        .with_data(serde_json::json!({
            "intentId": pending.intent_id,
            "state": pending.state,
        }))),
    }
}

pub(crate) async fn cancel_inner(
    app: &DemoApp,
    params: CancelParams,
) -> Result<ExchangeOrder, ExchangeError> {
    let backend = app.backend_by_symbol(&params.symbol)?;
    let user = params.user_id.unwrap_or(0);
    let (sequence, orig_client_order_id) = if let Some(order_id) = params.order_id {
        (order_id, params.orig_client_order_id.clone())
    } else if let Some(client_id) = params.orig_client_order_id.as_deref() {
        let intent_id = backend
            .ledger_intent_id_for(user, client_id)
            .ok_or_else(|| ExchangeError::new(400, -2011, "Unknown order sent."))?;
        let view = backend
            .ledger_order(intent_id)
            .await?
            .ok_or_else(|| ExchangeError::new(400, -2011, "Unknown order sent."))?;
        let sequence = view.order.engine_sequence.ok_or_else(|| {
            ExchangeError::new(
                400,
                -2011,
                "Order has no engine sequence yet; retry after it is accepted.",
            )
        })?;
        (sequence, Some(client_id.to_string()))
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
            side: OrderSide::Buy,
            price: Fixed::ZERO,
            sequence,
        })
        .await?;
    let intent = backend
        .ledger_order_by_sequence(sequence)
        .await?
        .ok_or_else(|| ExchangeError::new(400, -2011, "Unknown order sent."))?;
    let mut order =
        exchange_order_from_intent(&backend.id, &intent, orig_client_order_id.as_deref());
    if matches!(order.status.as_str(), "NEW" | "PARTIALLY_FILLED") {
        order.status = "CANCELED".to_string();
        order.is_working = false;
    }
    order.client_order_id = params.new_client_order_id.unwrap_or(order.client_order_id);
    order.orig_client_order_id = orig_client_order_id;
    order.transact_time = now_ms();
    order.update_time = now_ms();
    let _ = result;
    Ok(order)
}

pub(crate) async fn query_order_inner(
    app: &DemoApp,
    params: QueryOrderParams,
) -> Result<ExchangeOrder, ExchangeError> {
    let backend = app.backend_by_symbol(&params.symbol)?;
    let user = params.user_id.unwrap_or(0);
    let (intent, client_order_id) = if let Some(order_id) = params.order_id {
        let intent = backend
            .ledger_order_by_sequence(order_id)
            .await?
            .ok_or_else(|| ExchangeError::new(400, -2011, "Unknown order sent."))?;
        (intent, params.orig_client_order_id)
    } else if let Some(client_id) = params.orig_client_order_id {
        let intent_id = backend
            .ledger_intent_id_for(user, &client_id)
            .ok_or_else(|| ExchangeError::new(400, -2011, "Unknown order sent."))?;
        let view = backend
            .ledger_order(intent_id)
            .await?
            .ok_or_else(|| ExchangeError::new(400, -2011, "Unknown order sent."))?;
        (view.order, Some(client_id))
    } else {
        return Err(ExchangeError::new(
            400,
            -1102,
            "Either orderId or origClientOrderId must be sent.",
        ));
    };
    Ok(exchange_order_from_intent(
        &backend.id,
        &intent,
        client_order_id.as_deref(),
    ))
}

pub(crate) async fn open_orders_inner(
    app: &DemoApp,
    params: OpenOrdersParams,
) -> Result<Vec<ExchangeOrder>, ExchangeError> {
    let user = params.user_id.unwrap_or(0);
    let backends: Vec<std::sync::Arc<crate::state::EngineBackend>> = match params.symbol.as_deref()
    {
        Some(symbol) => vec![app.backend_by_symbol(symbol)?],
        None => app.targets(),
    };
    let mut orders = Vec::new();
    for backend in backends {
        let state = app.state(&backend.id, 200, Some(user), false).await?;
        for entry in state.orders.items.iter().chain(state.stops.items.iter()) {
            let query = backend.ledger_order_by_sequence(entry.order.sequence).await;
            if let Ok(Some(intent)) = query {
                orders.push(exchange_order_from_intent(&backend.id, &intent, None));
            } else {
                orders.push(exchange_order_from_engine(&backend.id, &entry.order));
            }
        }
    }
    Ok(orders)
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
    app.refresh_effective_phases().await;
    let mut symbols = Vec::new();
    for backend in app.targets() {
        if backend.product != crate::freeze::Product::Spot {
            continue;
        }
        let config = backend.symbol_config().await?;
        symbols.push(exchange_symbol(&backend.info(), &config));
    }
    Ok(ExchangeInfo {
        timezone: "UTC".to_string(),
        server_time: now_ms(),
        rate_limits: Vec::new(),
        exchange_filters: Vec::new(),
        symbols,
    })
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
        symbol: symbol_name(&info.id),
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
        quantity_step: Some(quantity_step),
        quote_decimals: Some(quote_decimals),
        target_id: info.id.clone(),
        label: info.label.clone(),
        phase: info.phase.clone(),
        chain_revision: info.chain_revision,
        group: info.group.clone(),
        market_data: info.market_data,
        market_data_symbol: info.market_data_symbol.clone(),
        ledger: info.ledger_target > 0,
    }
}

fn exchange_order_from_intent(
    target: &str,
    intent: &matchengine_ledger::types::OrderIntent,
    client_order_id: Option<&str>,
) -> ExchangeOrder {
    let order = &intent.engine_order;
    ExchangeOrder {
        symbol: symbol_name(target),
        order_id: intent.engine_sequence.unwrap_or(0),
        order_list_id: ORDER_LIST_ID,
        client_order_id: client_order_id
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("seq-{}", intent.engine_sequence.unwrap_or(0))),
        orig_client_order_id: None,
        transact_time: order.timestamp,
        price: intent.price,
        orig_qty: intent.volume,
        executed_qty: intent.filled_volume,
        cummulative_quote_qty: Fixed::notional(intent.price, intent.filled_volume)
            .unwrap_or(Fixed::ZERO),
        status: exchange_status(intent.state),
        time_in_force: exchange_tif(order.tif),
        order_type: exchange_order_type_from_order(order),
        side: exchange_side(engine_side(intent.side)),
        stop_price: order.stop_price,
        iceberg_qty: order.display_volume,
        time: order.timestamp,
        update_time: order.timestamp,
        is_working: matches!(
            intent.state,
            matchengine_ledger::types::OrderState::Open
                | matchengine_ledger::types::OrderState::PartiallyFilled
        ),
        working_time: order.timestamp,
        self_trade_prevention_mode: "NONE".to_string(),
        orig_quote_order_qty: if order.volume_unit == VolumeUnit::Quote {
            order.requested_volume
        } else {
            Fixed::ZERO
        },
        fills: None,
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
    event_id.log_index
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

fn exchange_status(state: matchengine_ledger::types::OrderState) -> String {
    use matchengine_ledger::types::OrderState as State;
    match state {
        State::PendingSubmit | State::Open | State::Unknown => "NEW",
        State::PartiallyFilled => "PARTIALLY_FILLED",
        State::Filled => "FILLED",
        State::Cancelled => "CANCELED",
        State::Rejected => "REJECTED",
        State::Expired => "EXPIRED",
    }
    .to_string()
}

fn exchange_status_from_str(state: &str) -> String {
    match state {
        "pending_submit" | "open" | "unknown" => "NEW",
        "partially_filled" => "PARTIALLY_FILLED",
        "filled" => "FILLED",
        "cancelled" => "CANCELED",
        "rejected" => "REJECTED",
        "expired" => "EXPIRED",
        other => other,
    }
    .to_string()
}

fn exchange_side(side: OrderSide) -> String {
    match side {
        OrderSide::Buy => "BUY",
        OrderSide::Sell => "SELL",
    }
    .to_string()
}

fn engine_side(side: matchengine_ledger::types::OrderSide) -> OrderSide {
    match side {
        matchengine_ledger::types::OrderSide::Buy => OrderSide::Buy,
        matchengine_ledger::types::OrderSide::Sell => OrderSide::Sell,
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use actix_web::App;
    use actix_web::test as actix_test;

    use crate::state::OrderEntryMode;
    use crate::state::TargetSpec;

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
    fn status_mapping_matches_exchange_labels() {
        use matchengine_ledger::types::OrderState as State;
        assert_eq!("NEW", exchange_status(State::Open));
        assert_eq!("PARTIALLY_FILLED", exchange_status(State::PartiallyFilled));
        assert_eq!("CANCELED", exchange_status(State::Cancelled));
        assert_eq!("REJECTED", exchange_status(State::Rejected));
        assert_eq!("EXPIRED", exchange_status(State::Expired));
    }

    #[test]
    fn client_order_ids_are_opaque_but_safe() {
        assert!(validate_client_order_id("web-1").is_ok());
        assert!(validate_client_order_id("bad id").is_err());
        assert!(validate_client_order_id("").is_err());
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
            price_decimals: None,
            price_tick: None,
            quantity_decimals: None,
            quantity_step: None,
            quote_decimals: None,
            order_entry: Some(OrderEntryMode::Inline),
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
}
