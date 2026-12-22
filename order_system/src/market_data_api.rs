//! Public REST market-data projection for the Binance-shaped BFF surfaces
//! (`/api/v3/*`, `/fapi/v1/*`) plus options `historicalTrades` (#63j).
//!
//! Depth, trades, aggregate trades and tickers are projected from the
//! replicated engine book and event window (with a REST fallback for WS gap
//! recovery); kline history is delegated to the configured market-data
//! service, and perpetual mark/funding/open-interest reads come from the
//! configured mark service, the market-data service, or the replicated perp
//! risk checkpoint.

#![allow(clippy::result_large_err)]

use std::sync::Arc;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use actix_web::HttpRequest;
use actix_web::HttpResponse;
use actix_web::get;
use actix_web::http::StatusCode;
use actix_web::web;
use matchengine_perp_ledger::mark::MarkView;
use matchengine_perp_ledger::types::InstrumentRiskView;
use matchengine_raft::match_result::MatchEvent;
use matchengine_raft::match_result::MatchEventKind;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::OrderSide;
use serde_json::Value;
use serde_json::json;

use crate::eapi::OptionsApiState;
use crate::error::ErrorEnvelope;
use crate::error::binance_kind_for_code;
use crate::freeze::Product;
use crate::options_api::book_sequence;
use crate::options_api::engine_depth_levels;
use crate::options_api::last_trade;
use crate::options_api::recent_events;
use crate::options_api::ticker_from;
use crate::options_api::trade_id;
use crate::state::ApiError;
use crate::state::DemoApp;
use crate::state::EngineBackend;

const DEFAULT_DEPTH_LIMIT: usize = 100;
const MAX_DEPTH_LIMIT: usize = 5_000;
/// The engine `orderbook_depth:<n>` read caps at 200 levels per side.
const ENGINE_DEPTH_CAP: usize = 200;
const DEFAULT_TRADE_LIMIT: usize = 500;
const MAX_TRADE_LIMIT: usize = 1_000;
const DAY_MS: u64 = 86_400_000;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |value| value.as_millis() as u64)
}

fn error_response(status: StatusCode, code: i64, msg: impl Into<String>) -> HttpResponse {
    ErrorEnvelope::new(status, code, msg, binance_kind_for_code(code)).response()
}

fn api_error_response(error: ApiError) -> HttpResponse {
    ErrorEnvelope::from_api(&error).response()
}

fn compact_symbol(symbol: &str) -> String {
    symbol
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn invalid_symbol(symbol: &str) -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        "invalid_symbol",
        format!("Invalid symbol: {symbol}"),
    )
}

fn resolve_spot(app: &DemoApp, symbol: &str) -> Result<Arc<EngineBackend>, ApiError> {
    let wanted = compact_symbol(symbol);
    if wanted.is_empty() {
        return Err(invalid_symbol(symbol));
    }
    app.targets()
        .into_iter()
        .filter(|backend| backend.product == Product::Spot)
        .find(|backend| {
            let id = compact_symbol(&backend.id);
            let label = compact_symbol(&backend.label);
            let public = compact_symbol(&backend.public_symbol());
            let feed = compact_symbol(backend.market_data_symbol());
            id == wanted || label == wanted || public == wanted || feed == wanted
        })
        .ok_or_else(|| invalid_symbol(symbol))
}

fn resolve_perp(app: &DemoApp, symbol: &str) -> Result<Arc<EngineBackend>, ApiError> {
    let wanted = compact_symbol(symbol);
    if wanted.is_empty() {
        return Err(invalid_symbol(symbol));
    }
    app.targets()
        .into_iter()
        .filter(|backend| backend.product == Product::Perpetual)
        .find(|backend| {
            let id = compact_symbol(&backend.id);
            let label = compact_symbol(&backend.label);
            let public = compact_symbol(&backend.public_symbol());
            let feed = compact_symbol(backend.market_data_symbol());
            id == wanted
                || id.strip_suffix("perp") == Some(wanted.as_str())
                || label == wanted
                || public == wanted
                || feed == wanted
        })
        .ok_or_else(|| invalid_symbol(symbol))
}

fn parse_pairs(request: &HttpRequest) -> Result<Vec<(String, String)>, HttpResponse> {
    if request.query_string().is_empty() {
        return Ok(Vec::new());
    }
    serde_urlencoded::from_str(request.query_string())
        .map_err(|_| error_response(StatusCode::BAD_REQUEST, -1100, "Invalid query string."))
}

fn param<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.trim())
        .filter(|value| !value.is_empty())
}

fn required_symbol(pairs: &[(String, String)]) -> Result<String, HttpResponse> {
    param(pairs, "symbol")
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            error_response(
                StatusCode::BAD_REQUEST,
                -1102,
                "Mandatory parameter 'symbol' was not sent, was empty/null, or malformed.",
            )
        })
}

fn parse_limit(
    pairs: &[(String, String)],
    default: usize,
    max: usize,
) -> Result<usize, HttpResponse> {
    match param(pairs, "limit") {
        None => Ok(default),
        Some(raw) => {
            let limit = raw
                .parse::<usize>()
                .map_err(|_| error_response(StatusCode::BAD_REQUEST, -1130, "Invalid limit."))?;
            if !(1..=max).contains(&limit) {
                return Err(error_response(
                    StatusCode::BAD_REQUEST,
                    -1130,
                    format!("Invalid limit; expected 1..={max}."),
                ));
            }
            Ok(limit)
        }
    }
}

fn parse_from_id(pairs: &[(String, String)]) -> Result<Option<u64>, HttpResponse> {
    match param(pairs, "fromId") {
        None => Ok(None),
        Some(raw) => raw
            .parse::<u64>()
            .map(Some)
            .map_err(|_| error_response(StatusCode::BAD_REQUEST, -1130, "Invalid fromId.")),
    }
}

fn parse_u64_param(pairs: &[(String, String)], key: &str) -> Result<Option<u64>, HttpResponse> {
    match param(pairs, key) {
        None => Ok(None),
        Some(raw) => raw
            .parse::<u64>()
            .map(Some)
            .map_err(|_| error_response(StatusCode::BAD_REQUEST, -1130, format!("Invalid {key}."))),
    }
}

struct DepthView {
    bids: Vec<[String; 2]>,
    asks: Vec<[String; 2]>,
    last_update_id: u64,
    time: u64,
}

async fn depth_view(backend: &EngineBackend, limit: usize) -> Result<DepthView, ApiError> {
    let levels = limit.min(ENGINE_DEPTH_CAP);
    let depth = engine_depth_levels(backend, levels).await?;
    let sequence = book_sequence(backend).await.unwrap_or(0);
    Ok(DepthView {
        bids: depth
            .bids
            .iter()
            .take(levels)
            .map(|level| [level.price.to_string(), level.volume.to_string()])
            .collect(),
        asks: depth
            .asks
            .iter()
            .take(levels)
            .map(|level| [level.price.to_string(), level.volume.to_string()])
            .collect(),
        last_update_id: sequence,
        time: now_ms(),
    })
}

async fn recent_fills(backend: &EngineBackend) -> Result<Vec<MatchEvent>, ApiError> {
    let events = recent_events(backend).await?;
    Ok(events
        .into_iter()
        .filter(|event| event.kind == MatchEventKind::Fill)
        .collect())
}

fn is_buyer_maker(fill: &MatchEvent) -> bool {
    fill.side == OrderSide::Sell
}

fn trade_row(fill: &MatchEvent, time: u64) -> Value {
    json!({
        "id": trade_id(fill),
        "price": fill.price,
        "qty": fill.volume,
        "quoteQty": fill.quote_volume,
        "time": time,
        "isBuyerMaker": is_buyer_maker(fill),
    })
}

fn spot_trade_row(fill: &MatchEvent, time: u64) -> Value {
    let mut row = trade_row(fill, time);
    row["isBestMatch"] = json!(true);
    row
}

fn recent_trade_rows(fills: &[MatchEvent], limit: usize, time: u64, spot: bool) -> Vec<Value> {
    let start = fills.len().saturating_sub(limit);
    fills[start..]
        .iter()
        .map(|fill| {
            if spot {
                spot_trade_row(fill, time)
            } else {
                trade_row(fill, time)
            }
        })
        .collect()
}

fn historical_trade_rows(
    fills: &[MatchEvent],
    limit: usize,
    from_id: Option<u64>,
    time: u64,
    spot: bool,
) -> Vec<Value> {
    let selected: Vec<&MatchEvent> = match from_id {
        Some(from_id) => fills
            .iter()
            .filter(|fill| trade_id(fill) >= from_id)
            .take(limit)
            .collect(),
        None => {
            let start = fills.len().saturating_sub(limit);
            fills[start..].iter().collect()
        }
    };
    selected
        .into_iter()
        .map(|fill| {
            if spot {
                spot_trade_row(fill, time)
            } else {
                trade_row(fill, time)
            }
        })
        .collect()
}

fn aggregate_trade_rows(fills: &[MatchEvent], limit: usize, time: u64) -> Vec<Value> {
    struct Aggregate {
        order_sequence: u64,
        side: OrderSide,
        price: Fixed,
        quantity: Fixed,
        quote_quantity: Fixed,
        first_id: u64,
        last_id: u64,
    }
    let mut aggregates: Vec<Aggregate> = Vec::new();
    for fill in fills {
        let id = trade_id(fill);
        if let Some(last) = aggregates.last_mut()
            && last.order_sequence == fill.order_sequence
            && last.side == fill.side
            && last.price == fill.price
        {
            last.quantity += fill.volume;
            last.quote_quantity += fill.quote_volume;
            last.last_id = id;
            continue;
        }
        aggregates.push(Aggregate {
            order_sequence: fill.order_sequence,
            side: fill.side,
            price: fill.price,
            quantity: fill.volume,
            quote_quantity: fill.quote_volume,
            first_id: id,
            last_id: id,
        });
    }
    let start = aggregates.len().saturating_sub(limit);
    aggregates[start..]
        .iter()
        .map(|aggregate| {
            json!({
                "a": aggregate.first_id,
                "p": aggregate.price,
                "q": aggregate.quantity,
                "f": aggregate.first_id,
                "l": aggregate.last_id,
                "T": time,
                "m": aggregate.side == OrderSide::Sell,
                "M": true,
                "quoteQty": aggregate.quote_quantity,
            })
        })
        .collect()
}

async fn ticker_row(backend: &EngineBackend, now: u64) -> Result<Value, ApiError> {
    let depth = engine_depth_levels(backend, ENGINE_DEPTH_CAP).await?;
    let events = recent_events(backend).await?;
    let last = last_trade(backend).await?;
    let ticker = ticker_from(&events, &depth, last);
    let fills: Vec<&MatchEvent> = events
        .iter()
        .filter(|event| event.kind == MatchEventKind::Fill)
        .collect();
    let last_qty = fills.last().map_or(Fixed::ZERO, |fill| fill.volume);
    let change = ticker.last - ticker.open;
    let percent = if ticker.open > Fixed::ZERO {
        change * Fixed::from_units(100) / ticker.open
    } else {
        Fixed::ZERO
    };
    let weighted = if ticker.volume > Fixed::ZERO {
        ticker.amount / ticker.volume
    } else {
        Fixed::ZERO
    };
    let bid_qty = depth.bids.first().map_or(Fixed::ZERO, |level| level.volume);
    let ask_qty = depth.asks.first().map_or(Fixed::ZERO, |level| level.volume);
    Ok(json!({
        "symbol": backend.info().symbol,
        "priceChange": change,
        "priceChangePercent": percent,
        "weightedAvgPrice": weighted,
        "prevClosePrice": ticker.open,
        "lastPrice": ticker.last,
        "lastQty": last_qty,
        "bidPrice": ticker.bid,
        "bidQty": bid_qty,
        "askPrice": ticker.ask,
        "askQty": ask_qty,
        "openPrice": ticker.open,
        "highPrice": ticker.high,
        "lowPrice": ticker.low,
        "volume": ticker.volume,
        "quoteVolume": ticker.amount,
        "openTime": now.saturating_sub(DAY_MS),
        "closeTime": now,
        "firstId": ticker.first_trade_id,
        "lastId": ticker.last_trade_id,
        "count": ticker.trades,
    }))
}

async fn book_ticker_row(backend: &EngineBackend, now: u64) -> Result<Value, ApiError> {
    let depth = engine_depth_levels(backend, 5).await?;
    let sequence = book_sequence(backend).await.unwrap_or(0);
    let bid = depth.bids.first();
    let ask = depth.asks.first();
    Ok(json!({
        "symbol": backend.info().symbol,
        "bidPrice": bid.map_or(Fixed::ZERO, |level| level.price),
        "bidQty": bid.map_or(Fixed::ZERO, |level| level.volume),
        "askPrice": ask.map_or(Fixed::ZERO, |level| level.price),
        "askQty": ask.map_or(Fixed::ZERO, |level| level.volume),
        "time": now,
        "lastUpdateId": sequence,
    }))
}

fn market_data_base(addr: &str) -> String {
    if addr.starts_with("http://") || addr.starts_with("https://") {
        addr.trim_end_matches('/').to_string()
    } else {
        format!("http://{}", addr.trim_end_matches('/'))
    }
}

/// Forwards a kline request to the target's configured market-data service
/// with the public symbol rewritten to the feed symbol (#63g).
async fn proxy_klines(
    pairs: &[(String, String)],
    backend: &EngineBackend,
    state: &OptionsApiState,
) -> HttpResponse {
    let Some(base) = backend.market_data_addr() else {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            -1001,
            "Kline history requires a configured market-data service.",
        );
    };
    let mut forwarded: Vec<(String, String)> = pairs.to_vec();
    let mut saw_symbol = false;
    for (key, value) in &mut forwarded {
        if key == "symbol" {
            *value = backend.market_data_symbol().to_string();
            saw_symbol = true;
        }
    }
    if !saw_symbol {
        forwarded.push((
            "symbol".to_string(),
            backend.market_data_symbol().to_string(),
        ));
    }
    let query = serde_urlencoded::to_string(&forwarded).unwrap_or_default();
    let url = if query.is_empty() {
        format!("{}/klines", market_data_base(base))
    } else {
        format!("{}/klines?{query}", market_data_base(base))
    };
    match state.http().get(url).send().await {
        Ok(response) if response.status().is_success() => match response.json::<Value>().await {
            Ok(body) => HttpResponse::Ok().json(body),
            Err(error) => error_response(
                StatusCode::BAD_GATEWAY,
                -1001,
                format!("Invalid market-data response: {error}"),
            ),
        },
        Ok(response) => error_response(
            StatusCode::BAD_GATEWAY,
            -1001,
            format!("Market-data service returned {}", response.status()),
        ),
        Err(error) => error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            -1001,
            format!("Market-data service unavailable: {error}"),
        ),
    }
}

fn validate_kline_query(pairs: &[(String, String)]) -> Result<(), HttpResponse> {
    if param(pairs, "interval").is_none() {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            -1102,
            "Mandatory parameter 'interval' was not sent, was empty/null, or malformed.",
        ));
    }
    if let Some(raw) = param(pairs, "limit") {
        let limit = raw
            .parse::<usize>()
            .map_err(|_| error_response(StatusCode::BAD_REQUEST, -1130, "Invalid limit."))?;
        if !(1..=1_500).contains(&limit) {
            return Err(error_response(
                StatusCode::BAD_REQUEST,
                -1130,
                "Invalid limit; expected 1..=1500.",
            ));
        }
    }
    Ok(())
}

fn parse_fixed(value: &Value) -> Option<Fixed> {
    serde_json::from_value::<Fixed>(value.clone()).ok()
}

#[derive(Debug, Clone)]
struct PremiumData {
    symbol: String,
    mark_price: Fixed,
    index_price: Fixed,
    estimated_settle_price: Fixed,
    last_funding_rate: Fixed,
    next_funding_time: u64,
    time: u64,
    open_interest: Fixed,
    insurance_balance: Fixed,
    funding_epoch: u64,
    epoch: u64,
    healthy: Option<bool>,
    reason: Option<String>,
    sources: Option<Vec<String>>,
}

impl PremiumData {
    fn from_mark_view(symbol: &str, view: &MarkView) -> Self {
        Self {
            symbol: symbol.to_string(),
            mark_price: view.mark,
            index_price: view.index,
            estimated_settle_price: view.index,
            last_funding_rate: view.funding_rate,
            next_funding_time: view.next_funding_ms,
            time: view.timestamp_ms,
            open_interest: view.open_interest,
            insurance_balance: view.insurance_balance,
            funding_epoch: view.funding_epoch,
            epoch: view.epoch,
            healthy: Some(view.healthy),
            reason: Some(view.reason.clone()),
            sources: Some(view.sources.clone()),
        }
    }

    fn from_risk(symbol: &str, risk: &InstrumentRiskView) -> Option<Self> {
        let mark = risk.mark?;
        Some(Self {
            symbol: symbol.to_string(),
            mark_price: mark.mark,
            index_price: mark.index,
            estimated_settle_price: mark.index,
            last_funding_rate: Fixed::ZERO,
            next_funding_time: 0,
            time: mark.timestamp_ms,
            open_interest: risk.open_interest,
            insurance_balance: risk.insurance.map_or(Fixed::ZERO, |fund| fund.balance),
            funding_epoch: risk.funding.map_or(0, |funding| funding.epoch),
            epoch: 0,
            healthy: None,
            reason: None,
            sources: None,
        })
    }

    fn from_json(symbol: &str, row: &Value) -> Option<Self> {
        let field = |name: &str| row.get(name).and_then(parse_fixed);
        Some(Self {
            symbol: symbol.to_string(),
            mark_price: field("markPrice")?,
            index_price: field("indexPrice").unwrap_or(Fixed::ZERO),
            estimated_settle_price: field("estimatedSettlePrice").unwrap_or(Fixed::ZERO),
            last_funding_rate: field("lastFundingRate").unwrap_or(Fixed::ZERO),
            next_funding_time: row
                .get("nextFundingTime")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            time: row.get("time").and_then(Value::as_u64).unwrap_or(0),
            open_interest: field("openInterest").unwrap_or(Fixed::ZERO),
            insurance_balance: field("insuranceBalance").unwrap_or(Fixed::ZERO),
            funding_epoch: row.get("fundingEpoch").and_then(Value::as_u64).unwrap_or(0),
            epoch: row.get("epoch").and_then(Value::as_u64).unwrap_or(0),
            healthy: row.get("healthy").and_then(Value::as_bool),
            reason: row
                .get("reason")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            sources: row.get("sources").and_then(Value::as_array).map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            }),
        })
    }

    fn to_json(&self) -> Value {
        let mut value = json!({
            "symbol": self.symbol,
            "markPrice": self.mark_price,
            "indexPrice": self.index_price,
            "estimatedSettlePrice": self.estimated_settle_price,
            "lastFundingRate": self.last_funding_rate,
            "nextFundingTime": self.next_funding_time,
            "interestRate": "0",
            "time": self.time,
            "openInterest": self.open_interest,
            "insuranceBalance": self.insurance_balance,
            "fundingEpoch": self.funding_epoch,
            "epoch": self.epoch,
        });
        if let Some(healthy) = self.healthy {
            value["healthy"] = json!(healthy);
        }
        if let Some(reason) = &self.reason {
            value["reason"] = json!(reason);
        }
        if let Some(sources) = &self.sources {
            value["sources"] = json!(sources);
        }
        value
    }
}

async fn premium_data(
    backend: &EngineBackend,
    state: &OptionsApiState,
) -> Result<PremiumData, HttpResponse> {
    let symbol = backend.info().symbol;
    if let Some(perp) = backend.perp() {
        match perp.mark_view().await {
            Ok(Some(view)) => return Ok(PremiumData::from_mark_view(&symbol, &view)),
            Ok(None) => {}
            Err(error) => {
                // A configured mark service that is unreachable must report
                // unavailable rather than inventing a mark from the ledger.
                if error.kind == "perp_mark_unavailable" {
                    return Err(api_error_response(error));
                }
            }
        }
    }
    if let Some(base) = backend.market_data_addr() {
        let url = format!(
            "{}/fapi/v1/premiumIndex?symbol={}",
            market_data_base(base),
            backend.market_data_symbol()
        );
        match state.http().get(url).send().await {
            Ok(response) if response.status().is_success() => {
                if let Ok(value) = response.json::<Value>().await
                    && let Some(data) = PremiumData::from_json(&symbol, &value)
                {
                    return Ok(data);
                }
            }
            Ok(_) | Err(_) => {}
        }
    }
    if let Some(perp) = backend.perp()
        && let Ok(Some(risk)) = perp.instrument_risk().await
        && let Some(data) = PremiumData::from_risk(&symbol, &risk)
    {
        return Ok(data);
    }
    Err(error_response(
        StatusCode::SERVICE_UNAVAILABLE,
        -1001,
        "Perpetual mark data is unavailable.",
    ))
}

async fn charge_market(
    app: &DemoApp,
    request: &HttpRequest,
    weight: u64,
) -> Result<crate::rate_limit::RateUsage, HttpResponse> {
    let api_key = request
        .headers()
        .get("X-MBX-APIKEY")
        .and_then(|value| value.to_str().ok());
    let key = crate::rate_limit::request_key(api_key, None, None);
    app.rate_limiter()
        .charge(&key, weight, 0)
        .await
        .map_err(|error| error.into_response())
}

fn attach_rate(usage: crate::rate_limit::RateUsage, mut response: HttpResponse) -> HttpResponse {
    usage.apply_headers(&mut response);
    response
}

#[get("/api/v3/depth")]
pub async fn spot_depth(app: web::Data<DemoApp>, request: HttpRequest) -> HttpResponse {
    let usage = match charge_market(&app, &request, 5).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match spot_depth_inner(&app, &request).await {
        Ok(body) => HttpResponse::Ok().json(body),
        Err(response) => response,
    };
    attach_rate(usage, response)
}

async fn spot_depth_inner(app: &DemoApp, request: &HttpRequest) -> Result<Value, HttpResponse> {
    let pairs = parse_pairs(request)?;
    let symbol = required_symbol(&pairs)?;
    let limit = parse_limit(&pairs, DEFAULT_DEPTH_LIMIT, MAX_DEPTH_LIMIT)?;
    let backend = resolve_spot(app, &symbol).map_err(api_error_response)?;
    let depth = depth_view(&backend, limit)
        .await
        .map_err(api_error_response)?;
    Ok(json!({
        "lastUpdateId": depth.last_update_id,
        "bids": depth.bids,
        "asks": depth.asks,
        "T": depth.time,
    }))
}

#[get("/api/v3/trades")]
pub async fn spot_trades(app: web::Data<DemoApp>, request: HttpRequest) -> HttpResponse {
    let usage = match charge_market(&app, &request, 5).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match spot_trades_inner(&app, &request, false).await {
        Ok(body) => HttpResponse::Ok().json(body),
        Err(response) => response,
    };
    attach_rate(usage, response)
}

#[get("/api/v3/historicalTrades")]
pub async fn spot_historical_trades(app: web::Data<DemoApp>, request: HttpRequest) -> HttpResponse {
    let usage = match charge_market(&app, &request, 5).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match spot_trades_inner(&app, &request, true).await {
        Ok(body) => HttpResponse::Ok().json(body),
        Err(response) => response,
    };
    attach_rate(usage, response)
}

async fn spot_trades_inner(
    app: &DemoApp,
    request: &HttpRequest,
    historical: bool,
) -> Result<Value, HttpResponse> {
    let pairs = parse_pairs(request)?;
    let symbol = required_symbol(&pairs)?;
    let limit = parse_limit(&pairs, DEFAULT_TRADE_LIMIT, MAX_TRADE_LIMIT)?;
    let from_id = if historical {
        parse_from_id(&pairs)?
    } else {
        None
    };
    let backend = resolve_spot(app, &symbol).map_err(api_error_response)?;
    let fills = recent_fills(&backend).await.map_err(api_error_response)?;
    let time = now_ms();
    let rows = if historical {
        historical_trade_rows(&fills, limit, from_id, time, true)
    } else {
        recent_trade_rows(&fills, limit, time, true)
    };
    Ok(Value::Array(rows))
}

#[get("/api/v3/aggTrades")]
pub async fn spot_agg_trades(app: web::Data<DemoApp>, request: HttpRequest) -> HttpResponse {
    let usage = match charge_market(&app, &request, 5).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match spot_agg_trades_inner(&app, &request).await {
        Ok(body) => HttpResponse::Ok().json(body),
        Err(response) => response,
    };
    attach_rate(usage, response)
}

async fn spot_agg_trades_inner(
    app: &DemoApp,
    request: &HttpRequest,
) -> Result<Value, HttpResponse> {
    let pairs = parse_pairs(request)?;
    let symbol = required_symbol(&pairs)?;
    let limit = parse_limit(&pairs, DEFAULT_TRADE_LIMIT, MAX_TRADE_LIMIT)?;
    let backend = resolve_spot(app, &symbol).map_err(api_error_response)?;
    let fills = recent_fills(&backend).await.map_err(api_error_response)?;
    Ok(Value::Array(aggregate_trade_rows(&fills, limit, now_ms())))
}

#[get("/api/v3/klines")]
pub async fn spot_klines(
    app: web::Data<DemoApp>,
    state: web::Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let usage = match charge_market(&app, &request, 2).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match spot_klines_inner(&app, &state, &request).await {
        Ok(response) => response,
        Err(response) => response,
    };
    attach_rate(usage, response)
}

async fn spot_klines_inner(
    app: &DemoApp,
    state: &OptionsApiState,
    request: &HttpRequest,
) -> Result<HttpResponse, HttpResponse> {
    let pairs = parse_pairs(request)?;
    let symbol = required_symbol(&pairs)?;
    validate_kline_query(&pairs)?;
    let backend = resolve_spot(app, &symbol).map_err(api_error_response)?;
    Ok(proxy_klines(&pairs, &backend, state).await)
}

#[get("/api/v3/ticker/24hr")]
pub async fn spot_ticker_24hr(app: web::Data<DemoApp>, request: HttpRequest) -> HttpResponse {
    let usage = match charge_market(&app, &request, 2).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match ticker_24hr_inner(&app, &request, Product::Spot).await {
        Ok(body) => HttpResponse::Ok().json(body),
        Err(response) => response,
    };
    attach_rate(usage, response)
}

#[get("/api/v3/ticker/bookTicker")]
pub async fn spot_ticker_book(app: web::Data<DemoApp>, request: HttpRequest) -> HttpResponse {
    let usage = match charge_market(&app, &request, 2).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match ticker_book_inner(&app, &request, Product::Spot).await {
        Ok(body) => HttpResponse::Ok().json(body),
        Err(response) => response,
    };
    attach_rate(usage, response)
}

async fn ticker_24hr_inner(
    app: &DemoApp,
    request: &HttpRequest,
    product: Product,
) -> Result<Value, HttpResponse> {
    let pairs = parse_pairs(request)?;
    let now = now_ms();
    if let Some(symbol) = param(&pairs, "symbol") {
        let backend = match product {
            Product::Spot => resolve_spot(app, symbol),
            Product::Perpetual => resolve_perp(app, symbol),
            Product::Options | Product::Delivery => Err(invalid_symbol(symbol)),
        }
        .map_err(api_error_response)?;
        return ticker_row(&backend, now).await.map_err(api_error_response);
    }
    let mut rows = Vec::new();
    for backend in app.targets() {
        if backend.product != product {
            continue;
        }
        rows.push(
            ticker_row(&backend, now)
                .await
                .map_err(api_error_response)?,
        );
    }
    Ok(Value::Array(rows))
}

async fn ticker_book_inner(
    app: &DemoApp,
    request: &HttpRequest,
    product: Product,
) -> Result<Value, HttpResponse> {
    let pairs = parse_pairs(request)?;
    let now = now_ms();
    if let Some(symbol) = param(&pairs, "symbol") {
        let backend = match product {
            Product::Spot => resolve_spot(app, symbol),
            Product::Perpetual => resolve_perp(app, symbol),
            Product::Options | Product::Delivery => Err(invalid_symbol(symbol)),
        }
        .map_err(api_error_response)?;
        return book_ticker_row(&backend, now)
            .await
            .map_err(api_error_response);
    }
    let mut rows = Vec::new();
    for backend in app.targets() {
        if backend.product != product {
            continue;
        }
        rows.push(
            book_ticker_row(&backend, now)
                .await
                .map_err(api_error_response)?,
        );
    }
    Ok(Value::Array(rows))
}

#[get("/fapi/v1/depth")]
pub async fn perp_depth(app: web::Data<DemoApp>, request: HttpRequest) -> HttpResponse {
    let usage = match charge_market(&app, &request, 5).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match perp_depth_inner(&app, &request).await {
        Ok(body) => HttpResponse::Ok().json(body),
        Err(response) => response,
    };
    attach_rate(usage, response)
}

async fn perp_depth_inner(app: &DemoApp, request: &HttpRequest) -> Result<Value, HttpResponse> {
    let pairs = parse_pairs(request)?;
    let symbol = required_symbol(&pairs)?;
    let limit = parse_limit(&pairs, DEFAULT_DEPTH_LIMIT, MAX_DEPTH_LIMIT)?;
    let backend = resolve_perp(app, &symbol).map_err(api_error_response)?;
    let depth = depth_view(&backend, limit)
        .await
        .map_err(api_error_response)?;
    Ok(json!({
        "lastUpdateId": depth.last_update_id,
        "bids": depth.bids,
        "asks": depth.asks,
        "E": depth.time,
        "T": depth.time,
    }))
}

#[get("/fapi/v1/trades")]
pub async fn perp_trades(app: web::Data<DemoApp>, request: HttpRequest) -> HttpResponse {
    let usage = match charge_market(&app, &request, 5).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match perp_trades_inner(&app, &request, false).await {
        Ok(body) => HttpResponse::Ok().json(body),
        Err(response) => response,
    };
    attach_rate(usage, response)
}

#[get("/fapi/v1/historicalTrades")]
pub async fn perp_historical_trades(app: web::Data<DemoApp>, request: HttpRequest) -> HttpResponse {
    let usage = match charge_market(&app, &request, 5).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match perp_trades_inner(&app, &request, true).await {
        Ok(body) => HttpResponse::Ok().json(body),
        Err(response) => response,
    };
    attach_rate(usage, response)
}

async fn perp_trades_inner(
    app: &DemoApp,
    request: &HttpRequest,
    historical: bool,
) -> Result<Value, HttpResponse> {
    let pairs = parse_pairs(request)?;
    let symbol = required_symbol(&pairs)?;
    let limit = parse_limit(&pairs, DEFAULT_TRADE_LIMIT, MAX_TRADE_LIMIT)?;
    let from_id = if historical {
        parse_from_id(&pairs)?
    } else {
        None
    };
    let backend = resolve_perp(app, &symbol).map_err(api_error_response)?;
    let fills = recent_fills(&backend).await.map_err(api_error_response)?;
    let time = now_ms();
    let rows = if historical {
        historical_trade_rows(&fills, limit, from_id, time, false)
    } else {
        recent_trade_rows(&fills, limit, time, false)
    };
    Ok(Value::Array(rows))
}

#[get("/fapi/v1/aggTrades")]
pub async fn perp_agg_trades(app: web::Data<DemoApp>, request: HttpRequest) -> HttpResponse {
    let usage = match charge_market(&app, &request, 5).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match perp_agg_trades_inner(&app, &request).await {
        Ok(body) => HttpResponse::Ok().json(body),
        Err(response) => response,
    };
    attach_rate(usage, response)
}

async fn perp_agg_trades_inner(
    app: &DemoApp,
    request: &HttpRequest,
) -> Result<Value, HttpResponse> {
    let pairs = parse_pairs(request)?;
    let symbol = required_symbol(&pairs)?;
    let limit = parse_limit(&pairs, DEFAULT_TRADE_LIMIT, MAX_TRADE_LIMIT)?;
    let backend = resolve_perp(app, &symbol).map_err(api_error_response)?;
    let fills = recent_fills(&backend).await.map_err(api_error_response)?;
    Ok(Value::Array(aggregate_trade_rows(&fills, limit, now_ms())))
}

#[get("/fapi/v1/klines")]
pub async fn perp_klines(
    app: web::Data<DemoApp>,
    state: web::Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let usage = match charge_market(&app, &request, 2).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match perp_klines_inner(&app, &state, &request).await {
        Ok(response) => response,
        Err(response) => response,
    };
    attach_rate(usage, response)
}

async fn perp_klines_inner(
    app: &DemoApp,
    state: &OptionsApiState,
    request: &HttpRequest,
) -> Result<HttpResponse, HttpResponse> {
    let pairs = parse_pairs(request)?;
    let symbol = required_symbol(&pairs)?;
    validate_kline_query(&pairs)?;
    let backend = resolve_perp(app, &symbol).map_err(api_error_response)?;
    Ok(proxy_klines(&pairs, &backend, state).await)
}

#[get("/fapi/v1/ticker/24hr")]
pub async fn perp_ticker_24hr(app: web::Data<DemoApp>, request: HttpRequest) -> HttpResponse {
    let usage = match charge_market(&app, &request, 2).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match ticker_24hr_inner(&app, &request, Product::Perpetual).await {
        Ok(body) => HttpResponse::Ok().json(body),
        Err(response) => response,
    };
    attach_rate(usage, response)
}

#[get("/fapi/v1/ticker/bookTicker")]
pub async fn perp_ticker_book(app: web::Data<DemoApp>, request: HttpRequest) -> HttpResponse {
    let usage = match charge_market(&app, &request, 2).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let response = match ticker_book_inner(&app, &request, Product::Perpetual).await {
        Ok(body) => HttpResponse::Ok().json(body),
        Err(response) => response,
    };
    attach_rate(usage, response)
}

#[get("/fapi/v1/premiumIndex")]
pub async fn perp_premium_index(
    app: web::Data<DemoApp>,
    state: web::Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let usage = match charge_market(&app, &request, 1).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let pairs = match parse_pairs(&request) {
        Ok(pairs) => pairs,
        Err(response) => return attach_rate(usage, response),
    };
    if let Some(symbol) = param(&pairs, "symbol") {
        let backend = match resolve_perp(&app, symbol) {
            Ok(backend) => backend,
            Err(error) => return attach_rate(usage, api_error_response(error)),
        };
        return match premium_data(&backend, &state).await {
            Ok(data) => attach_rate(usage, HttpResponse::Ok().json(data.to_json())),
            Err(response) => attach_rate(usage, response),
        };
    }
    let mut rows = Vec::new();
    for backend in app
        .targets()
        .into_iter()
        .filter(|backend| backend.product == Product::Perpetual)
    {
        match premium_data(&backend, &state).await {
            Ok(data) => rows.push(data.to_json()),
            Err(response) => return attach_rate(usage, response),
        }
    }
    attach_rate(usage, HttpResponse::Ok().json(rows))
}

#[get("/fapi/v1/fundingRate")]
pub async fn perp_funding_rate(
    app: web::Data<DemoApp>,
    state: web::Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let usage = match charge_market(&app, &request, 1).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let pairs = match parse_pairs(&request) {
        Ok(pairs) => pairs,
        Err(response) => return attach_rate(usage, response),
    };
    let symbol = match required_symbol(&pairs) {
        Ok(symbol) => symbol,
        Err(response) => return attach_rate(usage, response),
    };
    let limit = match parse_limit(&pairs, 100, MAX_TRADE_LIMIT) {
        Ok(limit) => limit,
        Err(response) => return attach_rate(usage, response),
    };
    let start_time = match parse_u64_param(&pairs, "startTime") {
        Ok(value) => value,
        Err(response) => return attach_rate(usage, response),
    };
    let end_time = match parse_u64_param(&pairs, "endTime") {
        Ok(value) => value,
        Err(response) => return attach_rate(usage, response),
    };
    let backend = match resolve_perp(&app, &symbol) {
        Ok(backend) => backend,
        Err(error) => return attach_rate(usage, api_error_response(error)),
    };
    let data = match premium_data(&backend, &state).await {
        Ok(data) => data,
        Err(response) => return attach_rate(usage, response),
    };
    let funding_time = if data.next_funding_time > 0 {
        data.next_funding_time
    } else {
        data.time
    };
    let in_range = start_time.is_none_or(|start| funding_time >= start)
        && end_time.is_none_or(|end| funding_time <= end);
    let rows = if in_range && limit > 0 {
        vec![json!({
            "symbol": data.symbol,
            "fundingTime": funding_time,
            "fundingRate": data.last_funding_rate,
            "markPrice": data.mark_price,
        })]
    } else {
        Vec::new()
    };
    attach_rate(usage, HttpResponse::Ok().json(rows))
}

#[get("/fapi/v1/openInterest")]
pub async fn perp_open_interest(
    app: web::Data<DemoApp>,
    state: web::Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let usage = match charge_market(&app, &request, 1).await {
        Ok(usage) => usage,
        Err(response) => return response,
    };
    let pairs = match parse_pairs(&request) {
        Ok(pairs) => pairs,
        Err(response) => return attach_rate(usage, response),
    };
    let symbol = match required_symbol(&pairs) {
        Ok(symbol) => symbol,
        Err(response) => return attach_rate(usage, response),
    };
    let backend = match resolve_perp(&app, &symbol) {
        Ok(backend) => backend,
        Err(error) => return attach_rate(usage, api_error_response(error)),
    };
    let data = match premium_data(&backend, &state).await {
        Ok(data) => data,
        Err(response) => return attach_rate(usage, response),
    };
    attach_rate(
        usage,
        HttpResponse::Ok().json(json!({
            "symbol": data.symbol,
            "openInterest": data.open_interest,
            "time": data.time,
        })),
    )
}
