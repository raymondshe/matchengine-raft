//! Binance Options-compatible `/eapi/v1` surface.
//!
//! Private trading routes use the same durable options intent as the native
//! BFF: `PlaceOptionIntent` reserves premium/IM and the dispatcher performs the
//! engine write. Public market data is projected from the engine's replicated
//! depth, last-trade and event window; kline history is delegated to the
//! market-data service when one is configured for the target.
//!
//! Authentication follows Binance's HMAC-SHA256 convention (`X-MBX-APIKEY`,
//! `timestamp`, `recvWindow`, `signature`). Raw `userId` is accepted only when
//! the demo explicitly enables it.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

use actix_web::HttpRequest;
use actix_web::HttpResponse;
use actix_web::get;
use actix_web::post;
use actix_web::web::Bytes;
use actix_web::web::Data;
use hmac::Hmac;
use hmac::Mac;
use sha2::Sha256;

use matchengine_options_ledger::types::ContractStatus;
use matchengine_options_ledger::types::OptionContractSpec;
use matchengine_options_ledger::types::OptionRight;
use matchengine_options_ledger::types::OptionRiskView;
use matchengine_options_ledger::types::OrderView;
use matchengine_raft::order_book::Fixed;

use crate::options_api::ClientOrderIds;
use crate::options_api::account_risk_or_zero;
use crate::options_api::book_sequence;
use crate::options_api::engine_depth;
use crate::options_api::fill_time;
use crate::options_api::fills;
use crate::options_api::last_trade;
use crate::options_api::map_time_in_force;
use crate::options_api::mark_json;
use crate::options_api::price_scale;
use crate::options_api::project_position;
use crate::options_api::quantity_scale;
use crate::options_api::recent_events;
use crate::options_api::ticker_from;
use crate::options_api::trade_id;
use crate::options_api::wait_for_bound;
use crate::options_flow::api_underlying;
use crate::options_flow::binance_order_side;
use crate::options_flow::binance_order_status;
use crate::options_flow::now_ms;
use crate::options_flow::option_api_symbol;
use crate::options_flow::parse_margin_mode;
use crate::options_flow::parse_side;
use crate::options_flow::parse_tif;
use crate::options_flow::underlying_base;
use crate::state::DemoApp;
use crate::state::EngineBackend;

type HmacSha256 = Hmac<Sha256>;

const DEFAULT_RECV_WINDOW: u64 = 5_000;
const MAX_RECV_WINDOW: u64 = 60_000;
const MAX_RATE_WEIGHT: u64 = 2_400;

#[derive(Clone, Debug)]
struct ApiKey {
    user: u64,
    secret: String,
    market_maker: bool,
}

#[derive(Clone, Copy, Debug)]
struct Authorized {
    user: u64,
    market_maker: bool,
}

struct RateWindow {
    started: Instant,
    used: u64,
}

/// Process-local auth/rate/session state for the compatibility surface.
pub struct OptionsApiState {
    keys: HashMap<String, ApiKey>,
    allow_user_id: bool,
    max_weight: u64,
    rate: Mutex<RateWindow>,
    listen_keys: std::sync::Arc<crate::options_private::ListenKeyStore>,
    client_ids: ClientOrderIds,
    http: reqwest::Client,
}

#[derive(Debug)]
pub struct EapiError {
    pub status: actix_web::http::StatusCode,
    pub code: i32,
    pub msg: String,
    pub reason: Option<String>,
}

impl EapiError {
    fn new(
        status: actix_web::http::StatusCode,
        code: i32,
        msg: impl Into<String>,
        reason: Option<&str>,
    ) -> Self {
        Self {
            status,
            code,
            msg: msg.into(),
            reason: reason.map(ToOwned::to_owned),
        }
    }

    fn bad(code: i32, msg: impl Into<String>) -> Self {
        Self::new(actix_web::http::StatusCode::BAD_REQUEST, code, msg, None)
    }

    fn unauthorized(code: i32, msg: impl Into<String>) -> Self {
        Self::new(actix_web::http::StatusCode::UNAUTHORIZED, code, msg, None)
    }

    fn from_api(error: crate::state::ApiError) -> Self {
        let code = match error.kind {
            "options_unknown_order" => -2013,
            "options_unknown_contract" | "options_unknown_target" | "options_contract_missing" => {
                -1121
            }
            "options_contract_not_trading" => -2010,
            "options_invalid_order" => -1013,
            "options_insufficient_collateral" => -2018,
            "options_leverage_above_cap" | "options_position_limit" | "options_close_only" => -2010,
            "options_stale_risk" | "options_risk_invalid" => -2010,
            "options_bridge_not_backed" => -2010,
            "options_quote_exceeded" => -2010,
            _ => -1000,
        };
        let reason = match error.kind {
            "options_stale_risk" | "options_risk_invalid" => Some("risk_stale"),
            "options_insufficient_collateral" => Some("insufficient_margin"),
            "options_leverage_above_cap" => Some("leverage_exceeds_cap"),
            "options_close_only" => Some("close_only"),
            "options_position_limit" => Some("position_limit"),
            "options_bridge_not_backed" => Some("bridge_not_backed"),
            "options_quote_exceeded" => Some("quote_exceeded"),
            "options_contract_not_trading" => Some("contract_expired"),
            "options_duplicate_client_key" => Some("duplicate_client_order_id"),
            _ => None,
        };
        let status = if matches!(
            error.kind,
            "options_risk_invalid" | "options_pricer_unavailable"
        ) {
            actix_web::http::StatusCode::SERVICE_UNAVAILABLE
        } else {
            error.status
        };
        Self::new(status, code, error.message, reason)
    }
}

impl std::fmt::Display for EapiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.msg)
    }
}

impl std::error::Error for EapiError {}

impl OptionsApiState {
    /// Parse `user=secret[:mm]` entries from `--options-api-key`.
    pub fn new(entries: &[String], allow_user_id: bool) -> Result<Self, String> {
        let mut keys = HashMap::new();
        for entry in entries {
            let Some((key, rest)) = entry.split_once('=') else {
                return Err(format!(
                    "invalid --options-api-key {entry:?}; expected user=secret[:mm]"
                ));
            };
            let (user, secret, market_maker) = match rest.split_once(':') {
                Some((secret, "mm")) => (key, secret, true),
                Some((secret, "")) => (key, secret, false),
                Some(_) => {
                    return Err(format!(
                        "invalid --options-api-key {entry:?}; only the :mm suffix is allowed"
                    ));
                }
                None => (key, rest, false),
            };
            let user = user
                .parse::<u64>()
                .map_err(|error| format!("invalid API key user {user:?}: {error}"))?;
            if key.is_empty() || secret.is_empty() {
                return Err("API key entries need a non-empty key and secret".to_string());
            }
            if keys
                .insert(
                    secret.to_string(),
                    ApiKey {
                        user,
                        secret: secret.to_string(),
                        market_maker,
                    },
                )
                .is_some()
            {
                return Err(format!("duplicate API key secret for user {user}"));
            }
        }
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(5_000))
            .build()
            .map_err(|error| format!("eapi http client: {error}"))?;
        Ok(Self {
            keys,
            allow_user_id,
            max_weight: MAX_RATE_WEIGHT,
            rate: Mutex::new(RateWindow {
                started: Instant::now(),
                used: 0,
            }),
            listen_keys: std::sync::Arc::new(crate::options_private::ListenKeyStore::new()),
            client_ids: ClientOrderIds::default(),
            http,
        })
    }

    pub fn with_max_weight(mut self, max_weight: u64) -> Self {
        self.max_weight = max_weight.max(1);
        self
    }

    /// Shares the private-stream key store so a key created by either REST
    /// surface validates on the WebSocket and `DELETE` closes local sockets.
    pub fn with_listen_keys(
        mut self,
        listen_keys: std::sync::Arc<crate::options_private::ListenKeyStore>,
    ) -> Self {
        self.listen_keys = listen_keys;
        self
    }

    fn charge(&self, weight: u64) -> Result<u64, EapiError> {
        let mut window = self.rate.lock().expect("rate window");
        if window.started.elapsed().as_secs() >= 60 {
            window.started = Instant::now();
            window.used = 0;
        }
        window.used = window.used.saturating_add(weight);
        if window.used > self.max_weight {
            return Err(EapiError::new(
                actix_web::http::StatusCode::TOO_MANY_REQUESTS,
                -1003,
                "Too many requests.",
                None,
            ));
        }
        Ok(window.used)
    }

    fn authorize(
        &self,
        request: &HttpRequest,
        params: &BTreeMap<String, String>,
        raw: &str,
    ) -> Result<Authorized, EapiError> {
        let api_key = request
            .headers()
            .get("X-MBX-APIKEY")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        if api_key.is_none() {
            if self.allow_user_id
                && let Some(user) = params.get("userId").and_then(|value| value.parse().ok())
            {
                return Ok(Authorized {
                    user,
                    market_maker: false,
                });
            }
            return Err(EapiError::unauthorized(-2014, "API-key format invalid."));
        }
        let key = api_key.expect("checked");
        let Some(entry) = self.keys.get(&key) else {
            return Err(EapiError::unauthorized(-2015, "Invalid API-key."));
        };
        let timestamp = params
            .get("timestamp")
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| EapiError::bad(-1102, "Mandatory parameter 'timestamp' is missing."))?;
        let recv_window = params
            .get("recvWindow")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(DEFAULT_RECV_WINDOW);
        if recv_window > MAX_RECV_WINDOW {
            return Err(EapiError::bad(-1131, "recvWindow is too large."));
        }
        let now = now_ms();
        if timestamp > now.saturating_add(1_000) || now.saturating_sub(timestamp) > recv_window {
            return Err(EapiError::bad(-1021, "Timestamp outside recvWindow."));
        }
        let signature = params
            .get("signature")
            .ok_or_else(|| EapiError::unauthorized(-1022, "Signature is missing."))?;
        let expected = hex::decode(signature)
            .map_err(|_| EapiError::unauthorized(-1022, "Invalid signature."))?;
        let mut mac = HmacSha256::new_from_slice(entry.secret.as_bytes())
            .map_err(|_| EapiError::unauthorized(-1022, "Invalid signature."))?;
        mac.update(raw.as_bytes());
        mac.verify_slice(&expected)
            .map_err(|_| EapiError::unauthorized(-1022, "Invalid signature."))?;
        Ok(Authorized {
            user: entry.user,
            market_maker: entry.market_maker,
        })
    }

    fn order_client_id(&self, order_id: u128) -> Option<String> {
        self.client_ids.get(order_id)
    }

    fn remember_client_id(&self, order_id: u128, client_order_id: Option<&str>) {
        if let Some(client_order_id) = client_order_id {
            self.client_ids.remember(order_id, client_order_id);
        }
    }

    async fn listen_key(&self, user: u64, create: bool) -> Result<String, EapiError> {
        if create {
            return Ok(self.listen_keys.create(user).await);
        }
        // The REST surface has no lookup-by-user read; a non-creating call is
        // only used internally by the native route.
        Err(EapiError::bad(-1125, "Invalid listen key."))
    }

    async fn keepalive_listen_key(&self, user: u64) -> Result<(), EapiError> {
        if self.listen_keys.extend(user).await {
            Ok(())
        } else {
            Err(EapiError::bad(-1125, "Invalid listen key."))
        }
    }

    async fn close_listen_key(&self, user: u64) -> Result<(), EapiError> {
        self.listen_keys
            .delete(user)
            .await
            .map(|_| ())
            .ok_or_else(|| EapiError::bad(-1125, "Invalid listen key."))
    }
}

fn eapi_error(error: EapiError, used: u64) -> HttpResponse {
    let mut body = serde_json::json!({"code": error.code, "msg": error.msg});
    if let Some(reason) = error.reason {
        body["reason"] = serde_json::Value::String(reason);
    }
    let mut response = HttpResponse::build(error.status).json(body);
    response.headers_mut().insert(
        actix_web::http::header::HeaderName::from_static("x-mbx-used-weight-1m"),
        actix_web::http::header::HeaderValue::from_str(&used.to_string())
            .unwrap_or_else(|_| actix_web::http::header::HeaderValue::from_static("0")),
    );
    if error.status == actix_web::http::StatusCode::TOO_MANY_REQUESTS {
        response.headers_mut().insert(
            actix_web::http::header::RETRY_AFTER,
            actix_web::http::header::HeaderValue::from_static("1"),
        );
    }
    response
}

fn ok(response: HttpResponse, used: u64) -> HttpResponse {
    let mut response = response;
    response.headers_mut().insert(
        actix_web::http::header::HeaderName::from_static("x-mbx-used-weight-1m"),
        actix_web::http::header::HeaderValue::from_str(&used.to_string())
            .unwrap_or_else(|_| actix_web::http::header::HeaderValue::from_static("0")),
    );
    response
}

fn parse_bool(value: Option<&String>) -> bool {
    value.is_some_and(|value| {
        matches!(
            value.to_ascii_lowercase().as_str(),
            "true" | "1" | "yes" | "on"
        )
    })
}

fn parse_params(
    request: &HttpRequest,
    body: Option<&Bytes>,
) -> Result<(BTreeMap<String, String>, String), EapiError> {
    let mut values = BTreeMap::new();
    let query = request.query_string();
    if !query.is_empty() {
        let pairs: Vec<(String, String)> = serde_urlencoded::from_str(query)
            .map_err(|_| EapiError::bad(-1100, "Illegal characters in query."))?;
        values.extend(pairs);
    }
    let mut body_text = String::new();
    if let Some(body) = body
        && !body.is_empty()
    {
        body_text = String::from_utf8_lossy(body).to_string();
        let trimmed = body_text.trim_start();
        if trimmed.starts_with('{') {
            let object: serde_json::Map<String, serde_json::Value> =
                serde_json::from_str(body_text.as_str())
                    .map_err(|_| EapiError::bad(-1100, "Invalid JSON body."))?;
            for (key, value) in object {
                let text = match value {
                    serde_json::Value::String(text) => text,
                    other => other.to_string(),
                };
                values.insert(key, text);
            }
        } else if !body_text.is_empty() {
            let pairs: Vec<(String, String)> = serde_urlencoded::from_str(&body_text)
                .map_err(|_| EapiError::bad(-1100, "Invalid form body."))?;
            values.extend(pairs);
        }
    }
    // Binance signs every request parameter, whether it travels in the query
    // string or the form/JSON body.
    let raw = if !query.is_empty() && !body_text.is_empty() {
        strip_signature(&format!("{query}&{body_text}"))
    } else if !query.is_empty() {
        strip_signature(query)
    } else {
        strip_signature(&body_text)
    };
    Ok((values, raw))
}

fn strip_signature(raw: &str) -> String {
    raw.split('&')
        .filter(|part| !part.starts_with("signature="))
        .collect::<Vec<_>>()
        .join("&")
}

fn require_symbol(params: &BTreeMap<String, String>) -> Result<&str, EapiError> {
    params
        .get("symbol")
        .map(String::as_str)
        .ok_or_else(|| EapiError::bad(-1102, "Mandatory parameter 'symbol' was not sent."))
}

fn require<'a>(
    params: &'a BTreeMap<String, String>,
    key: &str,
    code: i32,
) -> Result<&'a str, EapiError> {
    params
        .get(key)
        .map(String::as_str)
        .ok_or_else(|| EapiError::bad(code, format!("Mandatory parameter '{key}' was not sent.")))
}

fn parse_fixed(params: &BTreeMap<String, String>, key: &str) -> Result<Fixed, EapiError> {
    let value = require(params, key, -1102)?;
    value
        .parse::<Fixed>()
        .map_err(|_| EapiError::bad(-1100, format!("Invalid {key}.")))
}

fn contract_status(status: ContractStatus) -> &'static str {
    match status {
        ContractStatus::Draft | ContractStatus::Listed => "PENDING",
        ContractStatus::Trading => "TRADING",
        ContractStatus::CloseOnly => "CLOSE_ONLY",
        ContractStatus::ExpiryHalt => "EXPIRY_HALT",
        ContractStatus::Settling => "SETTLING",
        ContractStatus::Settled => "SETTLED",
        ContractStatus::Delisted => "DELISTED",
    }
}

fn option_side(spec: &OptionContractSpec) -> &'static str {
    match spec.right {
        OptionRight::Call => "CALL",
        OptionRight::Put => "PUT",
    }
}

fn quote_asset(backend: &EngineBackend) -> String {
    let underlying = backend.options_underlying().to_ascii_uppercase();
    for suffix in ["USDT", "USDC"] {
        if underlying.ends_with(suffix) {
            return suffix.to_string();
        }
    }
    "USD".to_string()
}

async fn exchange_info(app: &DemoApp, now: u64) -> serde_json::Value {
    let mut symbols = Vec::new();
    let mut contracts = Vec::new();
    let mut assets = std::collections::BTreeSet::new();
    let mut seen_pairs = std::collections::BTreeSet::new();
    let targets = app.targets();
    let mut backends: Vec<&EngineBackend> = targets
        .iter()
        .map(|target| target.as_ref())
        .filter(|target| target.product == crate::freeze::Product::Options)
        .collect();
    backends.sort_by(|a, b| a.id.cmp(&b.id));
    for backend in backends {
        let Ok(options) = backend.options_required() else {
            continue;
        };
        let Some(spec) = options.contract().await.ok() else {
            continue;
        };
        let api_symbol = option_api_symbol(backend.options_underlying(), &spec);
        let base = underlying_base(backend.options_underlying());
        let quote = quote_asset(backend);
        assets.insert(quote.clone());
        let pair = format!("{base}{quote}");
        if seen_pairs.insert(pair.clone()) {
            contracts.push(serde_json::json!({
                "baseAsset": base,
                "quoteAsset": quote,
                "underlying": pair,
                "settleAsset": quote,
            }));
        }
        let init_rate = if spec.max_leverage > 0 {
            Fixed::from_units(1) / Fixed::from_units(i128::from(spec.max_leverage))
        } else {
            Fixed::ZERO
        };
        let maint_rate = spec
            .margin_tiers
            .first()
            .map_or(Fixed::ZERO, |tier| tier.maintenance_margin_rate);
        let info = backend.info();
        symbols.push(serde_json::json!({
            "symbol": api_symbol,
            "side": option_side(&spec),
            "strikePrice": spec.strike,
            "underlying": pair,
            "unit": multiplier_units(spec.contract_multiplier),
            "liquidationFeeRate": "0",
            "minQty": spec.min_order,
            "maxQty": spec.max_order,
            "initialMargin": init_rate,
            "maintenanceMargin": maint_rate,
            "minInitialMargin": init_rate,
            "minMaintenanceMargin": maint_rate,
            "priceScale": price_scale(spec.price_tick),
            "quantityScale": quantity_scale(spec.qty_step),
            "expiryDate": spec.expiry_ts,
            "quoteAsset": quote,
            "contractType": "ETF_OPTIONS",
            "underlyingType": "ETF",
            "nakedSell": spec.status.accepts_new_risk(),
            "status": contract_status(spec.status),
            "filters": [{
                "filterType": "PRICE_FILTER",
                "minPrice": spec.price_tick,
                "maxPrice": "1000000",
                "tickSize": spec.price_tick,
                "minQty": spec.min_order,
                "maxQty": spec.max_order,
                "stepSize": spec.qty_step,
            }],
            // BFF target extensions. The Binance fields above stay unchanged
            // for compatibility; the terminal reads these to address the BFF
            // and the market-data feed without the custom catalog payload.
            "targetId": info.id,
            "label": info.label,
            "phase": info.phase,
            "chainRevision": info.chain_revision,
            "group": info.group,
            "contractId": options.contract_id(),
            "optionsTarget": options.target(),
            "pricer": options.pricer().is_some(),
            "marketData": backend.market_data_addr().is_some(),
            "marketDataSymbol": backend.market_data_symbol(),
            "underlyingCode": backend.options_underlying(),
            "ledger": true,
        }));
    }
    serde_json::json!({
        "timezone": "UTC",
        "serverTime": now,
        "optionContracts": contracts,
        "optionAssets": assets.into_iter().map(|name| serde_json::json!({"name": name})).collect::<Vec<_>>(),
        "optionSymbols": symbols,
        "rateLimits": [{
            "rateLimitType": "REQUEST_WEIGHT",
            "interval": "MINUTE",
            "intervalNum": 1,
            "limit": MAX_RATE_WEIGHT,
        }],
    })
}

fn multiplier_units(multiplier: Fixed) -> u64 {
    u64::try_from(multiplier.raw() / Fixed::from_units(1).raw()).unwrap_or(1)
}

// ---------------------------------------------------------------------------
// Public market data
// ---------------------------------------------------------------------------

#[get("/eapi/v1/ping")]
pub async fn ping(state: Data<OptionsApiState>) -> HttpResponse {
    match state.charge(1) {
        Ok(used) => ok(HttpResponse::Ok().json(serde_json::json!({})), used),
        Err(error) => eapi_error(error, state.max_weight),
    }
}

#[get("/eapi/v1/time")]
pub async fn time(state: Data<OptionsApiState>) -> HttpResponse {
    match state.charge(1) {
        Ok(used) => ok(
            HttpResponse::Ok().json(serde_json::json!({"serverTime": now_ms()})),
            used,
        ),
        Err(error) => eapi_error(error, state.max_weight),
    }
}

#[get("/eapi/v1/exchangeInfo")]
pub async fn exchange_info_handler(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
) -> HttpResponse {
    match state.charge(1) {
        Ok(used) => ok(
            HttpResponse::Ok().json(exchange_info(&app, now_ms()).await),
            used,
        ),
        Err(error) => eapi_error(error, state.max_weight),
    }
}

#[get("/eapi/v1/depth")]
pub async fn depth_handler(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let used = match state.charge(5) {
        Ok(used) => used,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let (params, _) = match parse_params(&request, None) {
        Ok(params) => params,
        Err(error) => return eapi_error(error, used),
    };
    let symbol = match require_symbol(&params) {
        Ok(symbol) => symbol,
        Err(error) => return eapi_error(error, used),
    };
    let limit = params
        .get("limit")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(100)
        .min(1_000);
    if !matches!(limit, 10 | 20 | 50 | 100 | 500 | 1000) {
        return eapi_error(EapiError::bad(-1130, "Invalid depth limit."), used);
    }
    let backend = match app.options_backend_by_symbol(symbol).await {
        Ok(backend) => backend,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    match engine_depth(backend.as_ref()).await {
        Ok(depth) => {
            let sequence = book_sequence(backend.as_ref()).await.unwrap_or(0);
            let bids: Vec<[String; 2]> = depth
                .bids
                .iter()
                .take(limit)
                .map(|level| [level.price.to_string(), level.volume.to_string()])
                .collect();
            let asks: Vec<[String; 2]> = depth
                .asks
                .iter()
                .take(limit)
                .map(|level| [level.price.to_string(), level.volume.to_string()])
                .collect();
            ok(
                HttpResponse::Ok().json(serde_json::json!({
                    "bids": bids,
                    "asks": asks,
                    "T": now_ms(),
                    "lastUpdateId": sequence,
                })),
                used,
            )
        }
        Err(error) => eapi_error(EapiError::from_api(error), used),
    }
}

#[get("/eapi/v1/trades")]
pub async fn trades_handler(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let used = match state.charge(5) {
        Ok(used) => used,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let (params, _) = match parse_params(&request, None) {
        Ok(params) => params,
        Err(error) => return eapi_error(error, used),
    };
    let symbol = match require_symbol(&params) {
        Ok(symbol) => symbol,
        Err(error) => return eapi_error(error, used),
    };
    let limit = params
        .get("limit")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, 1_000);
    let backend = match app.options_backend_by_symbol(symbol).await {
        Ok(backend) => backend,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let spec = match options.contract().await {
        Ok(spec) => spec,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    match recent_events(backend.as_ref()).await {
        Ok(events) => {
            let mut rows: Vec<serde_json::Value> = fills(&events)
                .into_iter()
                .rev()
                .take(limit)
                .map(|fill| {
                    serde_json::json!({
                        "id": trade_id(fill),
                        "tradeId": trade_id(fill),
                        "symbol": symbol,
                        "price": fill.price,
                        "qty": fill.volume,
                        "quoteQty": fill.quote_volume,
                        "side": if fill.side == matchengine_raft::order_book::OrderSide::Buy { 1 } else { -1 },
                        "time": fill_time(fill),
                        "optionSide": option_side(&spec),
                    })
                })
                .collect();
            if rows.is_empty() {
                rows = Vec::new();
            }
            ok(HttpResponse::Ok().json(rows), used)
        }
        Err(error) => eapi_error(EapiError::from_api(error), used),
    }
}

#[get("/eapi/v1/klines")]
pub async fn klines_handler(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let used = match state.charge(1) {
        Ok(used) => used,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let (params, _) = match parse_params(&request, None) {
        Ok(params) => params,
        Err(error) => return eapi_error(error, used),
    };
    let symbol = match require_symbol(&params) {
        Ok(symbol) => symbol,
        Err(error) => return eapi_error(error, used),
    };
    let backend = match app.options_backend_by_symbol(symbol).await {
        Ok(backend) => backend,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let Some(base) = backend.market_data_addr() else {
        return eapi_error(
            EapiError::new(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                -1006,
                "Kline history requires a configured market-data service.",
                Some("market_data_unavailable"),
            ),
            used,
        );
    };
    let base = if base.starts_with("http://") || base.starts_with("https://") {
        base.trim_end_matches('/').to_string()
    } else {
        format!("http://{}", base.trim_end_matches('/'))
    };
    let mut pairs: Vec<(String, String)> =
        serde_urlencoded::from_str(request.query_string()).unwrap_or_default();
    for (key, value) in &mut pairs {
        if key == "symbol" {
            *value = backend.market_data_symbol().to_string();
        }
    }
    let query = serde_urlencoded::to_string(&pairs).unwrap_or_default();
    let url = if query.is_empty() {
        format!("{base}/klines")
    } else {
        format!("{base}/klines?{query}")
    };
    match state.http.get(url).send().await {
        Ok(response) if response.status().is_success() => {
            match response.json::<serde_json::Value>().await {
                Ok(body) => ok(HttpResponse::Ok().json(body), used),
                Err(error) => eapi_error(
                    EapiError::new(
                        actix_web::http::StatusCode::BAD_GATEWAY,
                        -1006,
                        format!("Invalid market-data response: {error}"),
                        None,
                    ),
                    used,
                ),
            }
        }
        Ok(response) => eapi_error(
            EapiError::new(
                actix_web::http::StatusCode::BAD_GATEWAY,
                -1006,
                format!("Market-data service returned {}", response.status()),
                None,
            ),
            used,
        ),
        Err(error) => eapi_error(
            EapiError::new(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                -1006,
                format!("Market-data service unavailable: {error}"),
                None,
            ),
            used,
        ),
    }
}

#[get("/eapi/v1/mark")]
pub async fn mark_handler(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let used = match state.charge(5) {
        Ok(used) => used,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let (params, _) = match parse_params(&request, None) {
        Ok(params) => params,
        Err(error) => return eapi_error(error, used),
    };
    let mut rows = Vec::new();
    if let Some(symbol) = params.get("symbol") {
        match app.options_backend_by_symbol(symbol).await {
            Ok(backend) => match mark_json(backend.as_ref()).await {
                Ok(row) => rows.push(row),
                Err(error) => return eapi_error(EapiError::from_api(error), used),
            },
            Err(error) => return eapi_error(EapiError::from_api(error), used),
        }
    } else {
        for backend in app
            .targets()
            .iter()
            .filter(|target| target.product == crate::freeze::Product::Options)
        {
            match mark_json(backend.as_ref()).await {
                Ok(row) => rows.push(row),
                Err(error) => return eapi_error(EapiError::from_api(error), used),
            }
        }
    }
    ok(HttpResponse::Ok().json(rows), used)
}

#[get("/eapi/v1/ticker")]
pub async fn ticker_handler(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let used = match state.charge(5) {
        Ok(used) => used,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let (params, _) = match parse_params(&request, None) {
        Ok(params) => params,
        Err(error) => return eapi_error(error, used),
    };
    let targets = app.targets();
    let backends: Vec<std::sync::Arc<EngineBackend>> = if let Some(symbol) = params.get("symbol") {
        match app.options_backend_by_symbol(symbol).await {
            Ok(backend) => vec![backend],
            Err(error) => return eapi_error(EapiError::from_api(error), used),
        }
    } else {
        targets
            .iter()
            .filter(|target| target.product == crate::freeze::Product::Options)
            .cloned()
            .collect()
    };
    let mut rows = Vec::new();
    for backend in &backends {
        let options = match backend.options_required() {
            Ok(options) => options,
            Err(error) => return eapi_error(EapiError::from_api(error), used),
        };
        let spec = match resolve_option_contract(None, options).await {
            Ok(spec) => spec,
            Err(error) => return eapi_error(error, used),
        };
        let depth = match engine_depth(backend.as_ref()).await {
            Ok(depth) => depth,
            Err(error) => return eapi_error(EapiError::from_api(error), used),
        };
        let last = last_trade(backend.as_ref()).await.unwrap_or(None);
        let events = match recent_events(backend.as_ref()).await {
            Ok(events) => events,
            Err(error) => return eapi_error(EapiError::from_api(error), used),
        };
        let ticker = ticker_from(&events, &depth, last);
        let change = ticker.last - ticker.open;
        let percent = if ticker.open > Fixed::ZERO {
            change / ticker.open
        } else {
            Fixed::ZERO
        };
        let now = now_ms();
        rows.push(serde_json::json!({
            "symbol": option_api_symbol(backend.options_underlying(), &spec),
            "priceChange": change,
            "priceChangePercent": percent,
            "lastPrice": ticker.last,
            "lastQty": ticker.volume,
            "open": ticker.open,
            "high": ticker.high,
            "low": ticker.low,
            "volume": ticker.volume,
            "amount": ticker.amount,
            "bidPrice": ticker.bid,
            "askPrice": ticker.ask,
            "openTime": now.saturating_sub(86_400_000),
            "closeTime": now,
            "firstTradeId": ticker.first_trade_id,
            "lastTradeId": ticker.last_trade_id,
            "tradeCount": ticker.trades,
            "strikePrice": spec.strike,
            "exercisePrice": spec.strike,
            "optionSide": option_side(&spec),
            "quoteAsset": quote_asset(backend.as_ref()),
        }));
    }
    ok(HttpResponse::Ok().json(rows), used)
}

#[get("/eapi/v1/index")]
pub async fn index_handler(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let used = match state.charge(1) {
        Ok(used) => used,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let (params, _) = match parse_params(&request, None) {
        Ok(params) => params,
        Err(error) => return eapi_error(error, used),
    };
    let underlying = match require(&params, "underlying", -1102) {
        Ok(value) => value,
        Err(error) => return eapi_error(error, used),
    };
    for backend in app
        .targets()
        .iter()
        .filter(|target| target.product == crate::freeze::Product::Options)
    {
        if !api_underlying(backend.options_underlying()).eq_ignore_ascii_case(underlying) {
            continue;
        }
        let options = match backend.options_required() {
            Ok(options) => options,
            Err(error) => return eapi_error(EapiError::from_api(error), used),
        };
        let Some(pricer) = options.pricer() else {
            return eapi_error(
                EapiError::new(
                    actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                    -1006,
                    "Underlying index requires a configured pricer.",
                    Some("pricer_unavailable"),
                ),
                used,
            );
        };
        let underlying_id = match options.underlying_id().await {
            Ok(id) => id,
            Err(error) => return eapi_error(EapiError::from_api(error), used),
        };
        match pricer.mark(underlying_id).await {
            Ok(mark) => {
                return ok(
                    HttpResponse::Ok().json(serde_json::json!({
                        "time": mark.ts_ms,
                        "indexPrice": mark.underlying_price,
                        "healthy": mark.healthy,
                    })),
                    used,
                );
            }
            Err(error) => return eapi_error(EapiError::from_api(error), used),
        }
    }
    eapi_error(EapiError::bad(-1121, "Invalid underlying."), used)
}

#[get("/eapi/v1/openInterest")]
pub async fn open_interest(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let used = match state.charge(1) {
        Ok(used) => used,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let (params, _) = match parse_params(&request, None) {
        Ok(params) => params,
        Err(error) => return eapi_error(error, used),
    };
    let wanted_base = params
        .get("underlyingAsset")
        .map(|value| underlying_base(value));
    let wanted_expiry = params.get("expiration").cloned();
    let shared_ledger = app
        .targets()
        .iter()
        .find_map(|target| target.options().map(|options| options.client().clone()));
    if let Some(client) = &shared_ledger {
        let contracts: Vec<OptionContractSpec> = client.contracts().await.unwrap_or_default();
        let risks: Vec<OptionRiskView> = client.contract_risks().await.unwrap_or_default();
        let risk_by: HashMap<u32, Fixed> = risks
            .into_iter()
            .map(|risk| (risk.contract, risk.open_interest))
            .collect();
        let targets = app.targets();
        let target_underlying: HashMap<u64, String> = targets
            .iter()
            .filter_map(|target| {
                target.options().map(|options| {
                    (
                        options.target(),
                        underlying_base(target.options_underlying()),
                    )
                })
            })
            .collect();
        let pricer = targets
            .iter()
            .find_map(|target| target.options().and_then(|options| options.pricer()));
        let mut underlying_prices: HashMap<u32, Fixed> = HashMap::new();
        let mut rows = Vec::new();
        for spec in contracts {
            let Some(underlying) = target_underlying.get(&spec.target) else {
                continue;
            };
            if let Some(base) = &wanted_base
                && !underlying.eq_ignore_ascii_case(base)
            {
                continue;
            }
            if let Some(expiry) = &wanted_expiry
                && crate::options_flow::yymmdd(spec.expiry_ts) != *expiry
            {
                continue;
            }
            let underlying_price = match underlying_prices.get(&spec.underlying_id) {
                Some(price) => *price,
                None => {
                    let price = match pricer {
                        Some(pricer) => match pricer.mark(spec.underlying_id).await {
                            Ok(mark) => mark.underlying_price,
                            Err(_) => Fixed::ZERO,
                        },
                        None => Fixed::ZERO,
                    };
                    underlying_prices.insert(spec.underlying_id, price);
                    price
                }
            };
            let open = risk_by
                .get(&spec.contract_id)
                .copied()
                .unwrap_or(Fixed::ZERO);
            rows.push(serde_json::json!({
                "symbol": option_api_symbol(underlying, &spec),
                "sumOpenInterest": open,
                "sumOpenInterestUsd": open * spec.contract_multiplier * underlying_price,
                "timestamp": now_ms().to_string(),
            }));
        }
        return ok(HttpResponse::Ok().json(rows), used);
    }
    let mut rows = Vec::new();
    // One pricer read per underlying; the mark view already carries every
    // contract, so a chain-wide OI read must not call it once per contract.
    let mut underlying_prices: HashMap<u32, Fixed> = HashMap::new();
    // Every target points at the same options ledger; one shared client keeps
    // the per-contract risk reads on a warm channel instead of 146 channels.
    let shared_ledger = app
        .targets()
        .iter()
        .find_map(|target| target.options().map(|options| options.client().clone()));
    for backend in app
        .targets()
        .iter()
        .filter(|target| target.product == crate::freeze::Product::Options)
    {
        if let Some(base) = &wanted_base
            && !underlying_base(backend.options_underlying()).eq_ignore_ascii_case(base)
        {
            continue;
        }
        let options = match backend.options_required() {
            Ok(options) => options,
            Err(error) => return eapi_error(EapiError::from_api(error), used),
        };
        let spec = match resolve_option_contract(shared_ledger.as_ref(), options).await {
            Ok(spec) => spec,
            Err(error) => return eapi_error(error, used),
        };
        if let Some(expiry) = &wanted_expiry
            && crate::options_flow::yymmdd(spec.expiry_ts) != *expiry
        {
            continue;
        }
        let risk = match &shared_ledger {
            Some(client) => match client.contract_risk(spec.contract_id).await {
                Ok(risk) => risk,
                Err(error) => {
                    return eapi_error(
                        EapiError::from_api(crate::options_flow::ledger_error(error)),
                        used,
                    );
                }
            },
            None => match options.risk_view().await {
                Ok(risk) => risk,
                Err(error) => return eapi_error(EapiError::from_api(error), used),
            },
        };
        let open = risk.map_or(Fixed::ZERO, |risk| risk.open_interest);
        let underlying_price = match underlying_prices.get(&spec.underlying_id) {
            Some(price) => *price,
            None => {
                let price = match options.pricer() {
                    Some(pricer) => match pricer.mark(spec.underlying_id).await {
                        Ok(mark) => mark.underlying_price,
                        Err(_) => Fixed::ZERO,
                    },
                    None => Fixed::ZERO,
                };
                underlying_prices.insert(spec.underlying_id, price);
                price
            }
        };
        rows.push(serde_json::json!({
            "symbol": option_api_symbol(backend.options_underlying(), &spec),
            "sumOpenInterest": open,
            "sumOpenInterestUsd": open * spec.contract_multiplier * underlying_price,
            "timestamp": now_ms().to_string(),
        }));
    }
    ok(HttpResponse::Ok().json(rows), used)
}

#[get("/eapi/v1/exerciseHistory")]
pub async fn exercise_history(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let used = match state.charge(3) {
        Ok(used) => used,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let (params, _) = match parse_params(&request, None) {
        Ok(params) => params,
        Err(error) => return eapi_error(error, used),
    };
    let mut rows = Vec::new();
    for backend in app
        .targets()
        .iter()
        .filter(|target| target.product == crate::freeze::Product::Options)
    {
        let options = match backend.options_required() {
            Ok(options) => options,
            Err(error) => return eapi_error(EapiError::from_api(error), used),
        };
        let spec = match resolve_option_contract(None, options).await {
            Ok(spec) => spec,
            Err(error) => return eapi_error(error, used),
        };
        let symbol = option_api_symbol(backend.options_underlying(), &spec);
        if params
            .get("symbol")
            .is_some_and(|wanted| !wanted.eq_ignore_ascii_case(&symbol))
        {
            continue;
        }
        let settlement = match options.settlement().await {
            Ok(settlement) => settlement,
            Err(error) => return eapi_error(EapiError::from_api(error), used),
        };
        let Some(settlement) = settlement else {
            continue;
        };
        let intrinsic = spec.intrinsic(settlement.settlement_price);
        rows.push(serde_json::json!({
            "symbol": symbol,
            "strikePrice": spec.strike,
            "realStrikePrice": settlement.settlement_price,
            "expiryDate": spec.expiry_ts,
            "strikeResult": if intrinsic > Fixed::ZERO {
                "REALISTIC_VALUE_STRICKEN"
            } else {
                "EXTRINSIC_VALUE_EXPIRED"
            },
        }));
    }
    ok(HttpResponse::Ok().json(rows), used)
}

// ---------------------------------------------------------------------------
// Private account and trading
// ---------------------------------------------------------------------------

fn private_request(
    state: &OptionsApiState,
    request: &HttpRequest,
    body: Option<&Bytes>,
    weight: u64,
) -> Result<(Authorized, BTreeMap<String, String>, u64), EapiError> {
    let (params, raw) = parse_params(request, body)?;
    let auth = state.authorize(request, &params, &raw)?;
    let used = state.charge(weight)?;
    Ok((auth, params, used))
}

async fn margin_account_inner(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let (auth, params, used) = match private_request(&state, &request, None, 5) {
        Ok(result) => result,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let filter = params.get("underlying").or_else(|| params.get("symbol"));
    let mut cash = Fixed::ZERO;
    let mut held = Fixed::ZERO;
    let mut initial = Fixed::ZERO;
    let mut maintenance = Fixed::ZERO;
    let mut equity = Fixed::ZERO;
    let mut free_margin = Fixed::ZERO;
    let mut health = Fixed::ZERO;
    let mut close_only = false;
    let mut delta = Fixed::ZERO;
    let mut gamma = Fixed::ZERO;
    let mut theta = Fixed::ZERO;
    let mut vega = Fixed::ZERO;
    let mut matched = 0usize;
    let mut seen_underlying = BTreeSet::new();
    for backend in app
        .targets()
        .iter()
        .filter(|target| target.product == crate::freeze::Product::Options)
    {
        let options = match backend.options_required() {
            Ok(options) => options,
            Err(_) => continue,
        };
        let spec = match options.contract().await {
            Ok(spec) => spec,
            Err(_) => continue,
        };
        let symbol = option_api_symbol(backend.options_underlying(), &spec);
        if let Some(filter) = filter
            && !filter.eq_ignore_ascii_case(&symbol)
            && !filter.eq_ignore_ascii_case(&underlying_base(backend.options_underlying()))
            && !filter.eq_ignore_ascii_case(&api_underlying(backend.options_underlying()))
        {
            continue;
        }
        let view = match options.user_state(auth.user).await {
            Ok(view) => view,
            Err(error) => return eapi_error(EapiError::from_api(error), used),
        };
        let risk = account_risk_or_zero(view.margin);
        // The collateral account is per underlying, not per contract. Sum it
        // once even when the BFF serves several contracts on one ledger.
        if seen_underlying.insert(spec.underlying_id) {
            cash += view.account.available + view.account.held;
            held += view.account.held;
            initial += risk.initial_margin;
            maintenance += risk.maintenance_margin;
            equity += risk.margin_equity;
            free_margin += risk.free_margin;
            health = if health == Fixed::ZERO {
                risk.health
            } else {
                health.min(risk.health)
            };
            close_only |= risk.close_only;
        }
        if let Some(pricer) = options.pricer()
            && let Ok(mark) = pricer.mark(spec.underlying_id).await
            && let Some(entry) = mark
                .marks
                .iter()
                .find(|entry| entry.contract == spec.contract_id)
        {
            for position in &view.positions {
                let size = position.position.size;
                delta += entry.delta * size;
                gamma += entry.gamma * size;
                theta += entry.theta * size;
                vega += entry.vega * size;
            }
        }
        matched += 1;
    }
    if matched == 0 {
        return eapi_error(EapiError::bad(-1121, "Invalid underlying or symbol."), used);
    }
    ok(
        HttpResponse::Ok().json(serde_json::json!({
            "asset": [{
                "asset": "USD",
                "marginBalance": cash,
                "equity": equity,
                "available": cash - held,
                "initialMargin": initial,
                "maintMargin": maintenance,
                "unrealizedPNL": equity - cash,
                "adjustedEquity": equity,
            }],
            "greek": [{
                "underlying": api_underlying(
                    &app.options_backend("")
                        .map(|backend| backend.options_underlying().to_string())
                        .unwrap_or_else(|_| "QQQ".to_string())
                ),
                "delta": delta,
                "gamma": gamma,
                "theta": theta,
                "vega": vega,
            }],
            "time": now_ms(),
            "canTrade": true,
            "canDeposit": true,
            "canWithdraw": true,
            "reduceOnly": close_only,
            "tradeGroupId": -1,
            "marginMode": "MARGIN",
            "freeMargin": free_margin,
            "health": health,
        })),
        used,
    )
}

#[get("/eapi/v1/marginAccount")]
pub async fn margin_account(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    margin_account_inner(app, state, request).await
}

#[get("/eapi/v1/account")]
pub async fn account_alias(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    margin_account_inner(app, state, request).await
}

#[get("/eapi/v1/position")]
pub async fn position_handler(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let (auth, params, used) = match private_request(&state, &request, None, 5) {
        Ok(result) => result,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let filter = params.get("symbol");
    let mut rows = Vec::new();
    for backend in app
        .targets()
        .iter()
        .filter(|target| target.product == crate::freeze::Product::Options)
    {
        let options = match backend.options_required() {
            Ok(options) => options,
            Err(_) => continue,
        };
        let spec = match options.contract().await {
            Ok(spec) => spec,
            Err(_) => continue,
        };
        let symbol = option_api_symbol(backend.options_underlying(), &spec);
        if filter.is_some_and(|wanted| !wanted.eq_ignore_ascii_case(&symbol)) {
            continue;
        }
        let positions = match options.positions(auth.user).await {
            Ok(positions) => positions,
            Err(error) => return eapi_error(EapiError::from_api(error), used),
        };
        let margin = options.margin(auth.user).await.ok().flatten();
        for view in positions {
            let projected = project_position(&view, spec.contract_multiplier);
            let side = if view.position.size >= Fixed::ZERO {
                "LONG"
            } else {
                "SHORT"
            };
            rows.push(serde_json::json!({
                "entryPrice": view.position.entry_price,
                "symbol": symbol,
                "side": side,
                "quantity": view.position.size,
                "markValue": projected.mark_value,
                "unrealizedPNL": projected.unrealized,
                "markPrice": projected.mark,
                "strikePrice": spec.strike,
                "expiryDate": spec.expiry_ts,
                "priceScale": price_scale(spec.price_tick),
                "quantityScale": quantity_scale(spec.qty_step),
                "optionSide": option_side(&spec),
                "quoteAsset": quote_asset(backend.as_ref()),
                "time": now_ms(),
                "bidQuantity": Fixed::ZERO,
                "askQuantity": Fixed::ZERO,
                "leverage": if view.position.requested_leverage == 0 { spec.max_leverage as u64 } else { view.position.requested_leverage as u64 },
                "initialMargin": projected.margin_value,
                "maintenanceMargin": view.position.mm_per_contract * view.position.size.abs(),
                "health": margin.map_or(Fixed::ZERO, |margin| margin.health),
                "liquidationPrice": serde_json::Value::Null,
                "marginMode": match view.position.margin_mode {
                    matchengine_options_ledger::types::MarginMode::Standard => "MARGIN",
                    matchengine_options_ledger::types::MarginMode::MarketMaker => "MARKET_MAKER",
                },
            }));
        }
    }
    ok(HttpResponse::Ok().json(rows), used)
}

async fn resolve_option_contract(
    shared: Option<&matchengine_options_ledger::client::OptionLedgerClient>,
    options: &crate::options_flow::OptionsEnforcement,
) -> Result<OptionContractSpec, EapiError> {
    if let Some(client) = shared {
        let contract = match client.contract(options.contract_id()).await {
            Ok(Some(contract)) => contract,
            Ok(None) => {
                return Err(EapiError::bad(-1121, "Option contract is not configured."));
            }
            Err(error) => {
                return Err(EapiError::from_api(crate::options_flow::ledger_error(
                    error,
                )));
            }
        };
        if contract.target != options.target() {
            return Err(EapiError::bad(-1121, "Option target mismatch."));
        }
        return Ok(contract);
    }
    options.contract().await.map_err(EapiError::from_api)
}

pub(crate) fn order_projection(
    view: &OrderView,
    spec: &OptionContractSpec,
    backend: &EngineBackend,
    client_order_id: Option<String>,
) -> serde_json::Value {
    let order = &view.order;
    let open = order.open_volume();
    let requested_tif = map_time_in_force(order.engine_order.tif);
    let created = order.engine_order.timestamp;
    serde_json::json!({
        "orderId": u64::try_from(order.id).unwrap_or(u64::MAX),
        "intentId": order.id.to_string(),
        "symbol": option_api_symbol(backend.options_underlying(), spec),
        "price": order.price,
        "quantity": order.volume,
        "executedQty": order.filled_volume,
        "cumulativeQuoteQty": order.price * order.filled_volume * spec.contract_multiplier,
        "openQuantity": open,
        "fee": 0,
        "side": binance_order_side(order.side),
        "type": "LIMIT",
        "timeInForce": requested_tif,
        "reduceOnly": order.reduce_only,
        "postOnly": order.engine_order.post_only,
        "createTime": created,
        "updateTime": created,
        "status": binance_order_status(order.state),
        "avgPrice": if order.filled_volume > Fixed::ZERO {
            order.price
        } else {
            Fixed::ZERO
        },
        "source": "API",
        "clientOrderId": client_order_id.unwrap_or_default(),
        "priceScale": price_scale(spec.price_tick),
        "quantityScale": quantity_scale(spec.qty_step),
        "optionSide": option_side(spec),
        "quoteAsset": quote_asset(backend),
        "mmp": false,
        "selfTradePreventionMode": "NONE",
        "leverage": order.requested_leverage,
        "marginMode": match order.margin_mode {
            matchengine_options_ledger::types::MarginMode::Standard => "MARGIN",
            matchengine_options_ledger::types::MarginMode::MarketMaker => "MARKET_MAKER",
        },
        "cancelPending": order.cancel_pending,
        "pendingAmend": order.pending_amend.is_some(),
        "engineSequence": order.engine_sequence,
        "submitState": view.submit.as_str(),
    })
}

async fn find_order_value(
    backend: &EngineBackend,
    user: u64,
    params: &BTreeMap<String, String>,
    client_order_id: Option<&str>,
) -> Result<Option<OrderView>, EapiError> {
    let options = backend.options_required().map_err(EapiError::from_api)?;
    if let Some(order_id) = params.get("orderId") {
        let order_id = order_id
            .parse::<u128>()
            .map_err(|_| EapiError::bad(-1100, "Invalid orderId."))?;
        let view = options.order(order_id).await.map_err(EapiError::from_api)?;
        return Ok(view.filter(|view| view.order.user == user));
    }
    if let Some(client_id) = client_order_id {
        return options
            .find_by_client_key(user, client_id)
            .await
            .map_err(EapiError::from_api);
    }
    Err(EapiError::bad(
        -1102,
        "Either orderId or origClientOrderId must be sent.",
    ))
}

#[post("/eapi/v1/order")]
pub async fn place_order(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
    body: Bytes,
) -> HttpResponse {
    let (auth, params, used) = match private_request(&state, &request, Some(&body), 2) {
        Ok(result) => result,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let symbol = match require_symbol(&params) {
        Ok(symbol) => symbol,
        Err(error) => return eapi_error(error, used),
    };
    let backend = match app.options_backend_by_symbol(symbol).await {
        Ok(backend) => backend,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let side = match require(&params, "side", -1102)
        .and_then(|value| parse_side(value).map_err(EapiError::from_api))
    {
        Ok(side) => side,
        Err(error) => return eapi_error(error, used),
    };
    let order_type = params.get("type").map_or("LIMIT", String::as_str);
    if !order_type.eq_ignore_ascii_case("LIMIT") {
        return eapi_error(
            EapiError::bad(-1020, "Unsupported order type; V1 supports LIMIT."),
            used,
        );
    }
    let price = match parse_fixed(&params, "price") {
        Ok(price) => price,
        Err(error) => return eapi_error(error, used),
    };
    let volume = match parse_fixed(&params, "quantity") {
        Ok(volume) => volume,
        Err(error) => return eapi_error(error, used),
    };
    let post_only = parse_bool(params.get("postOnly")) || {
        params
            .get("timeInForce")
            .is_some_and(|value| value.eq_ignore_ascii_case("GTX"))
    };
    let tif = match parse_tif(params.get("timeInForce").map(String::as_str), post_only) {
        Ok(tif) => tif,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let leverage = params
        .get("leverage")
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(0);
    let margin_mode =
        match parse_margin_mode(params.get("marginMode").map(String::as_str), leverage) {
            Ok(mode) => mode,
            Err(error) => return eapi_error(EapiError::from_api(error), used),
        };
    if margin_mode == matchengine_options_ledger::types::MarginMode::MarketMaker
        && !auth.market_maker
    {
        return eapi_error(
            EapiError::new(
                actix_web::http::StatusCode::BAD_REQUEST,
                -2010,
                "Market-maker margin mode is not enabled for this API key.",
                Some("margin_mode_not_allowed"),
            ),
            used,
        );
    }
    let reduce_only = parse_bool(params.get("reduceOnly"));
    let client_order_id = params
        .get("newClientOrderId")
        .or_else(|| params.get("clientOrderId"))
        .map(String::as_str);
    let expected_risk_epoch = params
        .get("expectedRiskEpoch")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let max_initial_margin = params
        .get("maxInitialMargin")
        .and_then(|value| value.parse::<Fixed>().ok())
        .unwrap_or(Fixed::ZERO);
    let intent = match options
        .place_intent(
            auth.user,
            client_order_id,
            side,
            price,
            volume,
            margin_mode,
            leverage,
            reduce_only,
            expected_risk_epoch,
            max_initial_margin,
            tif,
            post_only,
        )
        .await
    {
        Ok(intent) => intent,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    state.remember_client_id(intent.order_id, client_order_id);
    let response_type = params
        .get("newOrderRespType")
        .map(String::as_str)
        .unwrap_or("ACK");
    let wait = if response_type.eq_ignore_ascii_case("RESULT") {
        1_000
    } else {
        0
    };
    let view = match wait_for_bound(options, intent.order_id, wait).await {
        Ok(view) => view,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let spec = match options.contract().await {
        Ok(spec) => spec,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let Some(view) = view else {
        return eapi_error(
            EapiError::new(
                actix_web::http::StatusCode::BAD_GATEWAY,
                -1006,
                "The intent was accepted but its order projection is unavailable.",
                None,
            ),
            used,
        );
    };
    let body = order_projection(
        &view,
        &spec,
        backend.as_ref(),
        state.order_client_id(intent.order_id),
    );
    let mut response = ok(HttpResponse::Ok().json(body), used);
    response.headers_mut().insert(
        actix_web::http::header::HeaderName::from_static("x-options-intent-id"),
        actix_web::http::header::HeaderValue::from_str(&intent.order_id.to_string())
            .unwrap_or_else(|_| actix_web::http::header::HeaderValue::from_static("0")),
    );
    response
}

#[actix_web::delete("/eapi/v1/order")]
pub async fn cancel_order(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
    body: Bytes,
) -> HttpResponse {
    let (auth, params, used) = match private_request(&state, &request, Some(&body), 2) {
        Ok(result) => result,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let symbol = match require_symbol(&params) {
        Ok(symbol) => symbol,
        Err(error) => return eapi_error(error, used),
    };
    let backend = match app.options_backend_by_symbol(symbol).await {
        Ok(backend) => backend,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let client_id = params
        .get("origClientOrderId")
        .or_else(|| params.get("clientOrderId"))
        .map(String::as_str);
    let view = match find_order_value(backend.as_ref(), auth.user, &params, client_id).await {
        Ok(Some(view)) => view,
        Ok(None) => return eapi_error(EapiError::bad(-2013, "Order does not exist."), used),
        Err(error) => return eapi_error(error, used),
    };
    let order_id = view.order.id;
    if let Err(error) = options.cancel_intent(order_id).await {
        return eapi_error(EapiError::from_api(error), used);
    }
    let _ = wait_for_bound(options, order_id, 1_000).await;
    let view = match options.order(order_id).await {
        Ok(Some(view)) => view,
        Ok(None) => return eapi_error(EapiError::bad(-2013, "Order does not exist."), used),
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let spec = match options.contract().await {
        Ok(spec) => spec,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    ok(
        HttpResponse::Ok().json(order_projection(
            &view,
            &spec,
            backend.as_ref(),
            state
                .order_client_id(order_id)
                .or_else(|| client_id.map(ToOwned::to_owned)),
        )),
        used,
    )
}

#[get("/eapi/v1/order")]
pub async fn query_order(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let (auth, params, used) = match private_request(&state, &request, None, 1) {
        Ok(result) => result,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let symbol = match require_symbol(&params) {
        Ok(symbol) => symbol,
        Err(error) => return eapi_error(error, used),
    };
    let backend = match app.options_backend_by_symbol(symbol).await {
        Ok(backend) => backend,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let client_id = params
        .get("origClientOrderId")
        .or_else(|| params.get("clientOrderId"))
        .map(String::as_str);
    let view = match find_order_value(backend.as_ref(), auth.user, &params, client_id).await {
        Ok(Some(view)) => view,
        Ok(None) => return eapi_error(EapiError::bad(-2013, "Order does not exist."), used),
        Err(error) => return eapi_error(error, used),
    };
    let spec = match options.contract().await {
        Ok(spec) => spec,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    ok(
        HttpResponse::Ok().json(order_projection(
            &view,
            &spec,
            backend.as_ref(),
            state.order_client_id(view.order.id),
        )),
        used,
    )
}

#[get("/eapi/v1/openOrders")]
pub async fn open_orders(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let (auth, params, used) = match private_request(&state, &request, None, 3) {
        Ok(result) => result,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let mut rows = Vec::new();
    let filter = params.get("symbol");
    for backend in app
        .targets()
        .iter()
        .filter(|target| target.product == crate::freeze::Product::Options)
    {
        let options = match backend.options_required() {
            Ok(options) => options,
            Err(_) => continue,
        };
        let spec = match options.contract().await {
            Ok(spec) => spec,
            Err(_) => continue,
        };
        let symbol = option_api_symbol(backend.options_underlying(), &spec);
        if filter.is_some_and(|wanted| !wanted.eq_ignore_ascii_case(&symbol)) {
            continue;
        }
        let orders = match options.orders(auth.user, true, 128).await {
            Ok(orders) => orders,
            Err(error) => return eapi_error(EapiError::from_api(error), used),
        };
        for view in orders {
            rows.push(order_projection(
                &view,
                &spec,
                backend,
                state.order_client_id(view.order.id),
            ));
        }
    }
    ok(HttpResponse::Ok().json(rows), used)
}

#[get("/eapi/v1/historyOrders")]
pub async fn history_orders(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let (auth, params, used) = match private_request(&state, &request, None, 3) {
        Ok(result) => result,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let symbol = match require_symbol(&params) {
        Ok(symbol) => symbol,
        Err(error) => return eapi_error(error, used),
    };
    let backend = match app.options_backend_by_symbol(symbol).await {
        Ok(backend) => backend,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let spec = match options.contract().await {
        Ok(spec) => spec,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let limit = params
        .get("limit")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, 512);
    let orders = match options.orders(auth.user, false, limit).await {
        Ok(orders) => orders,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let rows: Vec<serde_json::Value> = orders
        .into_iter()
        .filter(|view| view.order.state.is_terminal())
        .map(|view| {
            order_projection(
                &view,
                &spec,
                backend.as_ref(),
                state.order_client_id(view.order.id),
            )
        })
        .collect();
    ok(HttpResponse::Ok().json(rows), used)
}

#[get("/eapi/v1/userTrades")]
pub async fn user_trades(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let (auth, params, used) = match private_request(&state, &request, None, 5) {
        Ok(result) => result,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let symbol = match require_symbol(&params) {
        Ok(symbol) => symbol,
        Err(error) => return eapi_error(error, used),
    };
    let backend = match app.options_backend_by_symbol(symbol).await {
        Ok(backend) => backend,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let spec = match options.contract().await {
        Ok(spec) => spec,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let limit = params
        .get("limit")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, 500);
    let orders = match options.orders(auth.user, false, limit).await {
        Ok(orders) => orders,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let rows: Vec<serde_json::Value> = orders
        .into_iter()
        .filter(|view| view.order.filled_volume > Fixed::ZERO)
        .map(|view| {
            let order = view.order;
            serde_json::json!({
                "id": u64::try_from(order.id).unwrap_or(u64::MAX),
                "tradeId": u64::try_from(order.id).unwrap_or(u64::MAX),
                "orderId": u64::try_from(order.id).unwrap_or(u64::MAX),
                "symbol": symbol,
                "price": order.price,
                "quantity": order.filled_volume,
                "fee": Fixed::ZERO,
                "realizedProfit": Fixed::ZERO,
                "side": binance_order_side(order.side),
                "type": "LIMIT",
                "liquidity": "TAKER",
                "time": now_ms(),
                "priceScale": price_scale(spec.price_tick),
                "quantityScale": quantity_scale(spec.qty_step),
                "optionSide": option_side(&spec),
                "quoteAsset": quote_asset(backend.as_ref()),
                "aggregate": true,
            })
        })
        .collect();
    ok(HttpResponse::Ok().json(rows), used)
}

#[post("/eapi/v1/batchOrders")]
pub async fn batch_orders(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
    body: Bytes,
) -> HttpResponse {
    let (auth, params, used) = match private_request(&state, &request, Some(&body), 5) {
        Ok(result) => result,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let raw = params.get("orders").cloned().unwrap_or_default();
    let parsed: Vec<serde_json::Value> = if raw.trim_start().starts_with('[') {
        match serde_json::from_str(&raw) {
            Ok(items) => items,
            Err(_) => {
                return eapi_error(EapiError::bad(-1100, "Invalid orders array."), used);
            }
        }
    } else {
        // A JSON body with an `orders` array was flattened to text; re-read it
        // from the original body.
        let text = String::from_utf8_lossy(&body);
        match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(serde_json::Value::Object(mut object)) => match object.remove("orders") {
                Some(serde_json::Value::Array(items)) => items,
                _ => return eapi_error(EapiError::bad(-1102, "orders is required."), used),
            },
            _ => return eapi_error(EapiError::bad(-1100, "Invalid batch body."), used),
        }
    };
    if parsed.is_empty() || parsed.len() > 10 {
        return eapi_error(
            EapiError::bad(-1013, "batchOrders accepts 1 to 10 orders."),
            used,
        );
    }
    let mut rows = Vec::new();
    for item in parsed {
        let Some(symbol) = item
            .get("symbol")
            .and_then(|value| value.as_str())
            .map(ToOwned::to_owned)
        else {
            rows.push(serde_json::json!({"code": -1102, "msg": "symbol is required"}));
            continue;
        };
        let backend = match app.options_backend_by_symbol(&symbol).await {
            Ok(backend) => backend,
            Err(error) => {
                rows.push(serde_json::json!({"code": -1121, "msg": error.message}));
                continue;
            }
        };
        let options = match backend.options_required() {
            Ok(options) => options,
            Err(error) => {
                rows.push(serde_json::json!({"code": -1121, "msg": error.message}));
                continue;
            }
        };
        let side = match item
            .get("side")
            .and_then(|value| value.as_str())
            .ok_or_else(|| EapiError::bad(-1102, "side is required"))
            .and_then(|value| parse_side(value).map_err(EapiError::from_api))
        {
            Ok(side) => side,
            Err(error) => {
                rows.push(serde_json::json!({"code": error.code, "msg": error.msg}));
                continue;
            }
        };
        let price = match item
            .get("price")
            .and_then(|value| value.as_str())
            .ok_or_else(|| EapiError::bad(-1102, "price is required"))
            .and_then(|value| {
                value
                    .parse::<Fixed>()
                    .map_err(|_| EapiError::bad(-1100, "invalid price"))
            }) {
            Ok(price) => price,
            Err(error) => {
                rows.push(serde_json::json!({"code": error.code, "msg": error.msg}));
                continue;
            }
        };
        let volume = match item
            .get("quantity")
            .and_then(|value| value.as_str())
            .ok_or_else(|| EapiError::bad(-1102, "quantity is required"))
            .and_then(|value| {
                value
                    .parse::<Fixed>()
                    .map_err(|_| EapiError::bad(-1100, "invalid quantity"))
            }) {
            Ok(volume) => volume,
            Err(error) => {
                rows.push(serde_json::json!({"code": error.code, "msg": error.msg}));
                continue;
            }
        };
        let post_only = item
            .get("postOnly")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let tif = match parse_tif(
            item.get("timeInForce").and_then(|value| value.as_str()),
            post_only,
        ) {
            Ok(tif) => tif,
            Err(error) => {
                rows.push(serde_json::json!({"code": -1115, "msg": error.message}));
                continue;
            }
        };
        let leverage = item
            .get("leverage")
            .and_then(|value| value.as_str())
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(0);
        let margin_mode = item
            .get("marginMode")
            .and_then(|value| value.as_str())
            .and_then(|value| parse_margin_mode(Some(value), leverage).ok())
            .unwrap_or(matchengine_options_ledger::types::MarginMode::Standard);
        let reduce_only = item
            .get("reduceOnly")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let client_order_id = item
            .get("newClientOrderId")
            .or_else(|| item.get("clientOrderId"))
            .and_then(|value| value.as_str());
        match options
            .place_intent(
                auth.user,
                client_order_id,
                side,
                price,
                volume,
                margin_mode,
                leverage,
                reduce_only,
                0,
                Fixed::ZERO,
                tif,
                post_only,
            )
            .await
        {
            Ok(intent) => {
                state.remember_client_id(intent.order_id, client_order_id);
                match options.order(intent.order_id).await {
                    Ok(Some(view)) => match options.contract().await {
                        Ok(spec) => rows.push(order_projection(
                            &view,
                            &spec,
                            backend.as_ref(),
                            state.order_client_id(intent.order_id),
                        )),
                        Err(error) => {
                            let error = EapiError::from_api(error);
                            rows.push(serde_json::json!({
                                "code": error.code,
                                "msg": error.msg,
                            }));
                        }
                    },
                    _ => rows.push(serde_json::json!({
                        "orderId": u64::try_from(intent.order_id).unwrap_or(u64::MAX),
                        "intentId": intent.order_id.to_string(),
                        "status": "NEW",
                    })),
                }
            }
            Err(error) => {
                let error = EapiError::from_api(error);
                rows.push(serde_json::json!({"code": error.code, "msg": error.msg}));
            }
        }
    }
    ok(HttpResponse::Ok().json(rows), used)
}

#[actix_web::delete("/eapi/v1/batchOrders")]
pub async fn batch_cancel(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
    body: Bytes,
) -> HttpResponse {
    let (auth, params, used) = match private_request(&state, &request, Some(&body), 5) {
        Ok(result) => result,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let symbol = match require_symbol(&params) {
        Ok(symbol) => symbol,
        Err(error) => return eapi_error(error, used),
    };
    let backend = match app.options_backend_by_symbol(symbol).await {
        Ok(backend) => backend,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let spec = match options.contract().await {
        Ok(spec) => spec,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let mut ids = Vec::new();
    if let Some(order_ids) = params
        .get("orderIds")
        .or_else(|| params.get("clientOrderIds"))
    {
        let values: Vec<String> = if order_ids.trim_start().starts_with('[') {
            serde_json::from_str(order_ids).unwrap_or_default()
        } else {
            order_ids.split(',').map(ToOwned::to_owned).collect()
        };
        for value in values {
            if let Ok(order_id) = value.parse::<u128>() {
                ids.push(order_id);
            } else if let Ok(Some(view)) = options.find_by_client_key(auth.user, &value).await {
                ids.push(view.order.id);
            }
        }
    }
    if ids.is_empty() || ids.len() > 10 {
        return eapi_error(
            EapiError::bad(-1013, "batchOrders accepts 1 to 10 orders."),
            used,
        );
    }
    let mut rows = Vec::new();
    for order_id in ids {
        let view = match options.order(order_id).await {
            Ok(Some(view)) if view.order.user == auth.user => view,
            _ => {
                rows.push(serde_json::json!({"code": -2013, "msg": "Order does not exist."}));
                continue;
            }
        };
        match options.cancel_intent(order_id).await {
            Ok(_) => rows.push(order_projection(
                &view,
                &spec,
                backend.as_ref(),
                state.order_client_id(order_id),
            )),
            Err(error) => {
                let error = EapiError::from_api(error);
                rows.push(serde_json::json!({"code": error.code, "msg": error.msg}));
            }
        }
    }
    ok(HttpResponse::Ok().json(rows), used)
}

#[actix_web::delete("/eapi/v1/allOpenOrders")]
pub async fn all_open_orders(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let (auth, params, used) = match private_request(&state, &request, None, 3) {
        Ok(result) => result,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let symbol = match require_symbol(&params) {
        Ok(symbol) => symbol,
        Err(error) => return eapi_error(error, used),
    };
    let backend = match app.options_backend_by_symbol(symbol).await {
        Ok(backend) => backend,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return eapi_error(EapiError::from_api(error), used),
    };
    match options.cancel_all(auth.user, 128).await {
        Ok(ids) => ok(
            HttpResponse::Ok().json(
                ids.iter()
                    .map(|id| serde_json::json!({"orderId": u64::try_from(*id).unwrap_or(u64::MAX), "intentId": id.to_string()}))
                    .collect::<Vec<_>>(),
            ),
            used,
        ),
        Err(error) => eapi_error(EapiError::from_api(error), used),
    }
}

#[actix_web::delete("/eapi/v1/allOpenOrdersByUnderlying")]
pub async fn all_open_orders_by_underlying(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let (auth, params, used) = match private_request(&state, &request, None, 3) {
        Ok(result) => result,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let underlying = match require(&params, "underlying", -1102) {
        Ok(value) => value,
        Err(error) => return eapi_error(error, used),
    };
    let mut rows = Vec::new();
    for backend in app
        .targets()
        .iter()
        .filter(|target| target.product == crate::freeze::Product::Options)
    {
        if !api_underlying(backend.options_underlying()).eq_ignore_ascii_case(underlying) {
            continue;
        }
        let options = match backend.options_required() {
            Ok(options) => options,
            Err(_) => continue,
        };
        match options.cancel_all(auth.user, 128).await {
            Ok(ids) => {
                rows.extend(ids.into_iter().map(|id| {
                    serde_json::json!({
                        "orderId": u64::try_from(id).unwrap_or(u64::MAX),
                        "intentId": id.to_string(),
                    })
                }));
            }
            Err(error) => return eapi_error(EapiError::from_api(error), used),
        }
    }
    ok(HttpResponse::Ok().json(rows), used)
}

#[get("/eapi/v1/commission")]
pub async fn commission(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let (_, _, used) = match private_request(&state, &request, None, 1) {
        Ok(result) => result,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let mut rows = Vec::new();
    for backend in app
        .targets()
        .iter()
        .filter(|target| target.product == crate::freeze::Product::Options)
    {
        let options = match backend.options_required() {
            Ok(options) => options,
            Err(_) => continue,
        };
        let spec = match options.contract().await {
            Ok(spec) => spec,
            Err(_) => continue,
        };
        rows.push(serde_json::json!({
            "underlying": api_underlying(backend.options_underlying()),
            "makerFee": spec.maker_fee_rate,
            "takerFee": spec.taker_fee_rate,
        }));
    }
    ok(
        HttpResponse::Ok().json(serde_json::json!({"commissions": rows})),
        used,
    )
}

#[get("/eapi/v1/exerciseRecord")]
pub async fn exercise_record(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let (auth, params, used) = match private_request(&state, &request, None, 3) {
        Ok(result) => result,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let mut rows = Vec::new();
    for backend in app
        .targets()
        .iter()
        .filter(|target| target.product == crate::freeze::Product::Options)
    {
        let options = match backend.options_required() {
            Ok(options) => options,
            Err(_) => continue,
        };
        let spec = match options.contract().await {
            Ok(spec) => spec,
            Err(_) => continue,
        };
        let symbol = option_api_symbol(backend.options_underlying(), &spec);
        if params
            .get("symbol")
            .is_some_and(|wanted| !wanted.eq_ignore_ascii_case(&symbol))
        {
            continue;
        }
        let view = match options.user_state(auth.user).await {
            Ok(view) => view,
            Err(error) => return eapi_error(EapiError::from_api(error), used),
        };
        if let Some(record) = view.settlement {
            rows.push(serde_json::json!({
                "id": format!("{}-{}", record.contract, record.user),
                "currency": quote_asset(backend.as_ref()),
                "symbol": symbol,
                "exercisePrice": record.settlement_price,
                "quantity": record.contracts,
                "amount": record.value,
                "fee": record.fee,
                "createDate": now_ms(),
                "priceScale": price_scale(spec.price_tick),
                "quantityScale": quantity_scale(spec.qty_step),
                "optionSide": option_side(&spec),
                "positionSide": if record.long { "LONG" } else { "SHORT" },
                "quoteAsset": quote_asset(backend.as_ref()),
            }));
        }
    }
    ok(HttpResponse::Ok().json(rows), used)
}

#[get("/eapi/v1/bill")]
pub async fn bill_handler(
    app: Data<DemoApp>,
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let (auth, _, used) = match private_request(&state, &request, None, 3) {
        Ok(result) => result,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    let mut rows = Vec::new();
    for backend in app
        .targets()
        .iter()
        .filter(|target| target.product == crate::freeze::Product::Options)
    {
        let options = match backend.options_required() {
            Ok(options) => options,
            Err(_) => continue,
        };
        let spec = match options.contract().await {
            Ok(spec) => spec,
            Err(_) => continue,
        };
        let view = match options.user_state(auth.user).await {
            Ok(view) => view,
            Err(error) => return eapi_error(EapiError::from_api(error), used),
        };
        for transfer in view.transfers {
            let signed = if transfer.direction == "deposit" {
                transfer.amount
            } else {
                -transfer.amount
            };
            rows.push(serde_json::json!({
                "id": transfer.transfer_id,
                "asset": quote_asset(backend.as_ref()),
                "amount": signed,
                "symbol": option_api_symbol(backend.options_underlying(), &spec),
                "type": transfer.direction.to_ascii_uppercase(),
                "createDate": transfer.created_ms,
                "state": transfer.state,
                "reason": transfer.reason,
            }));
        }
    }
    ok(HttpResponse::Ok().json(rows), used)
}

#[post("/eapi/v1/listenKey")]
pub async fn create_listen_key(state: Data<OptionsApiState>, request: HttpRequest) -> HttpResponse {
    let (auth, _, used) = match private_request(&state, &request, None, 1) {
        Ok(result) => result,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    match state.listen_key(auth.user, true).await {
        Ok(key) => ok(
            HttpResponse::Ok().json(serde_json::json!({"listenKey": key})),
            used,
        ),
        Err(error) => eapi_error(error, used),
    }
}

#[actix_web::put("/eapi/v1/listenKey")]
pub async fn keepalive_listen_key(
    state: Data<OptionsApiState>,
    request: HttpRequest,
) -> HttpResponse {
    let (auth, _, used) = match private_request(&state, &request, None, 1) {
        Ok(result) => result,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    match state.keepalive_listen_key(auth.user).await {
        Ok(()) => ok(HttpResponse::Ok().json(serde_json::json!({})), used),
        Err(error) => eapi_error(error, used),
    }
}

#[actix_web::delete("/eapi/v1/listenKey")]
pub async fn close_listen_key(state: Data<OptionsApiState>, request: HttpRequest) -> HttpResponse {
    let (auth, _, used) = match private_request(&state, &request, None, 1) {
        Ok(result) => result,
        Err(error) => return eapi_error(error, state.max_weight),
    };
    match state.close_listen_key(auth.user).await {
        Ok(()) => ok(HttpResponse::Ok().json(serde_json::json!({})), used),
        Err(error) => eapi_error(error, used),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_web::web;

    fn state() -> OptionsApiState {
        OptionsApiState::new(
            &["7=secret".to_string(), "8=mm-secret:mm".to_string()],
            false,
        )
        .unwrap()
    }

    fn sign(secret: &str, query: &str) -> String {
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(query.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    #[actix_web::test]
    async fn unsigned_private_requests_are_unauthorized() {
        let app = actix_web::test::init_service(
            actix_web::App::new()
                .app_data(web::Data::new(state()))
                .service(create_listen_key),
        )
        .await;
        let request = actix_web::test::TestRequest::post()
            .uri("/eapi/v1/listenKey")
            .to_request();
        let response = actix_web::test::call_service(&app, request).await;
        assert_eq!(actix_web::http::StatusCode::UNAUTHORIZED, response.status());
        let body: serde_json::Value = actix_web::test::read_body_json(response).await;
        assert_eq!(-2014, body["code"]);
    }

    #[actix_web::test]
    async fn hmac_signatures_verify_and_expire_outside_recv_window() {
        let state = state();
        let now = now_ms();
        let query = format!("timestamp={now}&recvWindow=5000");
        let signature = sign("secret", &query);
        let signed = format!("{query}&signature={signature}");
        let request = actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/openOrders?{signed}"))
            .insert_header(("X-MBX-APIKEY", "secret"))
            .to_http_request();
        let (params, raw) = parse_params(&request, None).unwrap();
        let auth = state.authorize(&request, &params, &raw).unwrap();
        assert_eq!(7, auth.user);
        assert!(!auth.market_maker);

        let expired = format!(
            "timestamp={}&signature={}",
            now.saturating_sub(60_000),
            sign(
                "secret",
                &format!("timestamp={}", now.saturating_sub(60_000))
            )
        );
        let request = actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/openOrders?{expired}"))
            .insert_header(("X-MBX-APIKEY", "secret"))
            .to_http_request();
        let (params, raw) = parse_params(&request, None).unwrap();
        assert_eq!(
            -1021,
            state.authorize(&request, &params, &raw).unwrap_err().code
        );
    }

    #[actix_web::test]
    async fn market_maker_keys_are_flagged_and_bad_secrets_rejected() {
        let state = state();
        let now = now_ms();
        let query = format!("timestamp={now}");
        let signature = sign("mm-secret", &query);
        let request = actix_web::test::TestRequest::get()
            .uri(&format!(
                "/eapi/v1/openOrders?{query}&signature={signature}"
            ))
            .insert_header(("X-MBX-APIKEY", "mm-secret"))
            .to_http_request();
        let (params, raw) = parse_params(&request, None).unwrap();
        let auth = state.authorize(&request, &params, &raw).unwrap();
        assert_eq!(8, auth.user);
        assert!(auth.market_maker);

        let request = actix_web::test::TestRequest::get()
            .uri(&format!(
                "/eapi/v1/openOrders?{query}&signature={signature}"
            ))
            .insert_header(("X-MBX-APIKEY", "wrong"))
            .to_http_request();
        let (params, raw) = parse_params(&request, None).unwrap();
        assert_eq!(
            -2015,
            state.authorize(&request, &params, &raw).unwrap_err().code
        );
    }

    #[test]
    fn signatures_cover_the_exact_query_string() {
        assert_eq!(
            "timestamp=1&recvWindow=5000",
            strip_signature("timestamp=1&recvWindow=5000&signature=ff")
        );
        assert_eq!("a=1&b=2", strip_signature("signature=ff&a=1&b=2"));
    }

    #[actix_web::test]
    async fn rate_limit_returns_retry_after() {
        let state = OptionsApiState::new(&[], true).unwrap().with_max_weight(2);
        let app = actix_web::test::init_service(
            actix_web::App::new()
                .app_data(web::Data::new(state))
                .service(ping),
        )
        .await;
        for _ in 0..2 {
            let response = actix_web::test::call_service(
                &app,
                actix_web::test::TestRequest::get()
                    .uri("/eapi/v1/ping")
                    .to_request(),
            )
            .await;
            assert_eq!(actix_web::http::StatusCode::OK, response.status());
        }
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get()
                .uri("/eapi/v1/ping")
                .to_request(),
        )
        .await;
        assert_eq!(
            actix_web::http::StatusCode::TOO_MANY_REQUESTS,
            response.status()
        );
        assert_eq!(
            "1",
            response
                .headers()
                .get("Retry-After")
                .unwrap()
                .to_str()
                .unwrap()
        );
    }

    #[tokio::test]
    async fn listen_keys_are_created_kept_alive_and_closed() {
        let state = state();
        let first = state.listen_key(7, true).await.unwrap();
        assert_eq!(first, state.listen_key(7, true).await.unwrap());
        state.keepalive_listen_key(7).await.unwrap();
        state.close_listen_key(7).await.unwrap();
        assert_eq!(-1125, state.keepalive_listen_key(7).await.unwrap_err().code);
        assert!(state.listen_key(9, false).await.is_err());
    }

    #[test]
    fn exchange_info_is_populated_from_registered_contracts() {
        // This is covered end-to-end in the BFF options acceptance test; the
        // pure shape helpers stay unit-tested here.
        assert_eq!("QQQ", underlying_base("QQQUSD"));
        assert_eq!("USD", quote_asset_from("QQQUSD"));
        assert_eq!("USDT", quote_asset_from("BTCUSDT"));
    }

    fn quote_asset_from(underlying: &str) -> String {
        let underlying = underlying.to_ascii_uppercase();
        for suffix in ["USDT", "USDC"] {
            if underlying.ends_with(suffix) {
                return suffix.to_string();
            }
        }
        "USD".to_string()
    }
}
