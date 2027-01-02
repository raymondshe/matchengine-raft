//! Native delivery-futures API (`/delivery/v1`).
//!
//! Minimal auth-free contract and mark routes plus per-user derivative read
//! aliases. Order placement/cancel/amend and user-scoped account reads stay on
//! `/api/v1/orders*`, `/api/v1/perp/account` and `/fapi/v1/openOrders`;
//! delivery targets reuse the same JSON shapes so the terminal can share the
//! perp workspace.

use std::sync::Arc;
use std::time::Duration;

use actix_web::HttpResponse;
use actix_web::get;
use actix_web::web::Data;
use actix_web::web::Path;
use actix_web::web::Query;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use crate::freeze::Product;
use crate::state::ApiError;
use crate::state::DemoApp;
use crate::state::EngineBackend;

const DELIVERY_CATALOG_TIMEOUT: Duration = Duration::from_millis(750);

fn compact_symbol(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn invalid_symbol(symbol: &str) -> ApiError {
    ApiError::new(
        actix_web::http::StatusCode::BAD_REQUEST,
        "invalid_symbol",
        format!("Invalid symbol: {symbol}"),
    )
}

fn fixed_decimals(value: matchengine_raft::order_book::Fixed) -> u8 {
    value
        .to_string()
        .split_once('.')
        .map_or(0, |(_, fraction)| fraction.len() as u8)
}

/// Effective delivery phase for the public contract document.
///
/// The replicated ledger contract is authoritative for lifecycle state. A
/// target-file phase that already blocks risk (for example `initializing`,
/// `unavailable` or a market-hours `closed`) is retained while the target is
/// risk-allowed, because it reflects engine/operator admission state that the
/// ledger status does not carry. A terminal ledger status must never be hidden
/// by stale `trading` metadata, and without a live contract the effective
/// trading status (which includes expiry and settlement time gates) still has
/// to block a stale phase.
fn contract_phase(
    info_phase: &str,
    live_status: Option<matchengine_delivery_ledger::types::DeliveryContractStatus>,
    trading_status: &str,
) -> String {
    let phase = info_phase.trim();
    if let Some(status) = live_status
        && status != matchengine_delivery_ledger::types::DeliveryContractStatus::Trading
    {
        return status.as_str().to_string();
    }
    if !phase.is_empty() && !crate::market_hours::phase_allows_trading(phase) {
        return phase.to_string();
    }
    let trading_status = trading_status.trim();
    if !trading_status.is_empty() && !trading_status.eq_ignore_ascii_case("TRADING") {
        return trading_status.to_ascii_lowercase();
    }
    if let Some(status) = live_status {
        return status.as_str().to_string();
    }
    if phase.is_empty() {
        "trading".to_string()
    } else {
        phase.to_string()
    }
}

fn resolve_delivery_backend(app: &DemoApp, value: &str) -> Result<Arc<EngineBackend>, ApiError> {
    let trimmed = value.trim();
    let wanted = compact_symbol(trimmed);
    if wanted.is_empty() {
        return Err(invalid_symbol(value));
    }
    let targets = app.targets();
    targets
        .iter()
        .filter(|backend| backend.product == Product::Delivery)
        .find(|backend| {
            let info = backend.info();
            backend.id.eq_ignore_ascii_case(trimmed)
                || compact_symbol(&backend.id) == wanted
                || compact_symbol(&backend.public_id()) == wanted
                || compact_symbol(&backend.public_symbol()) == wanted
                || compact_symbol(backend.delivery_display_alias().unwrap_or_default()) == wanted
                || compact_symbol(&backend.label) == wanted
                || compact_symbol(&info.market_data_symbol) == wanted
                || info
                    .delivery_contract
                    .is_some_and(|contract| contract.to_string() == trimmed)
                || info
                    .delivery_target
                    .is_some_and(|target| target.to_string() == trimmed)
        })
        .cloned()
        .ok_or_else(|| invalid_symbol(value))
}

async fn contract_json(backend: &EngineBackend) -> Value {
    let info = backend.info();
    let symbol_config = tokio::time::timeout(Duration::from_millis(750), backend.symbol_config())
        .await
        .ok()
        .and_then(|result| result.ok());
    let base = symbol_config
        .as_ref()
        .map(|config| config.base_asset.code.clone());
    let quote = symbol_config
        .as_ref()
        .map(|config| config.quote_asset.code.clone());
    let symbol_id = symbol_config.as_ref().map(|config| config.symbol_id);
    let base_asset_precision = symbol_config
        .as_ref()
        .map(|config| config.base_asset.decimals);
    let quote_asset_precision = symbol_config
        .as_ref()
        .map(|config| config.quote_asset.decimals);
    let base_asset_class = symbol_config
        .as_ref()
        .and_then(|config| serde_json::to_value(config.base_asset.class).ok());
    let quote_asset_class = symbol_config
        .as_ref()
        .and_then(|config| serde_json::to_value(config.quote_asset.class).ok());
    let fee_asset_policy = symbol_config
        .as_ref()
        .and_then(|config| serde_json::to_value(config.fee_asset_policy).ok());
    let live = match backend.delivery() {
        Some(delivery) => tokio::time::timeout(DELIVERY_CATALOG_TIMEOUT, delivery.contract())
            .await
            .ok()
            .and_then(|result| result.ok())
            .flatten(),
        None => None,
    };
    if let Some(spec) = live {
        let contract_type = serde_json::to_value(spec.contract_type).unwrap_or(Value::Null);
        let phase = contract_phase(&info.phase, Some(spec.status), &info.trading_status);
        let display_alias = if spec.display_alias.trim().is_empty() {
            info.delivery_display_alias.clone().unwrap_or_default()
        } else {
            spec.display_alias.clone()
        };
        return json!({
            "symbol": backend.public_symbol(),
            "id": backend.public_id(),
            "targetId": backend.target_id(),
            "label": backend.public_label(),
            "contract": spec.contract_id,
            "contractId": spec.contract_id,
            "status": spec.status.as_str(),
            "phase": phase,
            "tradingStatus": info.trading_status,
            "expiryTs": spec.expiry_ts,
            "lastTradeTs": spec.last_trade_ts,
            "settlementTs": spec.settlement_ts,
            "cutoffTime": spec.expiry_ts.saturating_sub(spec.cutoff_before_expiry_ms),
            "contractType": contract_type,
            "displayAlias": display_alias,
            "multiplier": spec.contract_multiplier,
            "priceTick": spec.price_tick,
            "qtyStep": spec.qty_step,
            "minOrder": spec.min_order,
            "maxOrder": spec.max_order,
            "maxPosition": spec.max_position,
            "maxLeverage": spec.max_leverage,
            "makerFee": spec.maker_fee_rate,
            "takerFee": spec.taker_fee_rate,
            "settlementFee": spec.settlement_fee_rate(),
            "insurancePool": spec.insurance_pool,
            "base": base,
            "quote": quote,
            "baseAsset": base,
            "quoteAsset": quote,
            "symbolId": symbol_id,
            "baseAssetPrecision": base_asset_precision,
            "quoteAssetPrecision": quote_asset_precision,
            "baseAssetClass": base_asset_class,
            "quoteAssetClass": quote_asset_class,
            "feeAssetPolicy": fee_asset_policy,
            "priceDecimals": info
                .price_decimals
                .unwrap_or_else(|| fixed_decimals(spec.price_tick)),
            "quantityDecimals": info
                .quantity_decimals
                .unwrap_or_else(|| fixed_decimals(spec.qty_step)),
            "quoteDecimals": info.quote_decimals.or(quote_asset_precision),
            "makerFeeRate": spec.maker_fee_rate,
            "takerFeeRate": spec.taker_fee_rate,
            "priceBandBps": spec.price_band_bps,
            "maxMarkAgeMs": spec.max_mark_age_ms,
            "maxMarkDeviationBps": spec.max_mark_deviation_bps,
            "settlementWindowMs": spec.settlement_window_ms,
            "minSettlementSamples": spec.min_settlement_samples,
        });
    }
    let status = if info.phase.trim().is_empty() {
        info.trading_status.to_ascii_lowercase()
    } else {
        info.phase.clone()
    };
    let phase = contract_phase(&info.phase, None, &info.trading_status);
    let price_tick = info.price_tick.clone().or_else(|| {
        symbol_config
            .as_ref()
            .map(|config| config.price_tick.to_string())
    });
    let qty_step = info.quantity_step.clone().or_else(|| {
        symbol_config
            .as_ref()
            .map(|config| config.base_lot.to_string())
    });
    let cutoff_time = info
        .cutoff_time
        .or(info.delivery_last_trade_ts)
        .or_else(|| {
            info.delivery_expiry_ts
                .map(|expiry| expiry.saturating_sub(600_000))
        });
    json!({
        "symbol": backend.public_symbol(),
        "id": backend.public_id(),
        "targetId": backend.target_id(),
        "label": backend.public_label(),
        "contract": info.delivery_contract,
        "contractId": info.delivery_contract,
        "status": status,
        "phase": phase,
        "tradingStatus": info.trading_status,
        "expiryTs": info.delivery_expiry_ts,
        "lastTradeTs": info.delivery_last_trade_ts,
        "settlementTs": info.delivery_settlement_ts,
        "cutoffTime": cutoff_time,
        "contractType": info.delivery_contract_type,
        "displayAlias": info.delivery_display_alias,
        "multiplier": info.delivery_multiplier,
        "priceTick": price_tick,
        "qtyStep": qty_step,
        "minOrder": Value::Null,
        "maxOrder": Value::Null,
        "maxPosition": Value::Null,
        "maxLeverage": Value::Null,
        "makerFee": Value::Null,
        "takerFee": Value::Null,
        "settlementFee": Value::Null,
        "insurancePool": Value::Null,
        "base": base,
        "quote": quote,
        "baseAsset": base,
        "quoteAsset": quote,
        "symbolId": symbol_id,
        "baseAssetPrecision": base_asset_precision,
        "quoteAssetPrecision": quote_asset_precision,
        "baseAssetClass": base_asset_class,
        "quoteAssetClass": quote_asset_class,
        "feeAssetPolicy": fee_asset_policy,
        "priceDecimals": info.price_decimals,
        "quantityDecimals": info.quantity_decimals,
        "quoteDecimals": info.quote_decimals.or(quote_asset_precision),
    })
}

/// Auth-free delivery contract catalog rendered from configured targets and,
/// when reachable, live delivery-ledger contract specs.
#[get("/delivery/v1/contracts")]
pub async fn contracts(app: Data<DemoApp>) -> HttpResponse {
    let mut rows = Vec::new();
    for backend in app
        .targets()
        .into_iter()
        .filter(|backend| backend.product == Product::Delivery)
    {
        rows.push(contract_json(backend.as_ref()).await);
    }
    HttpResponse::Ok().json(rows)
}

/// Proxy the delivery mark service for one contract, selected by target id,
/// symbol, display alias or contract id.
#[get("/delivery/v1/mark/{symbol}")]
pub async fn mark(app: Data<DemoApp>, symbol: Path<String>) -> HttpResponse {
    let backend = match resolve_delivery_backend(&app, &symbol.into_inner()) {
        Ok(backend) => backend,
        Err(error) => return crate::api::api_error(error),
    };
    let Some(delivery) = backend.delivery() else {
        return crate::api::api_error(ApiError::new(
            actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
            "delivery_ledger_unavailable",
            format!(
                "delivery ledger is not configured for {}",
                backend.public_symbol()
            ),
        ));
    };
    match delivery.mark_json().await {
        Ok(Some(value)) => HttpResponse::Ok().json(value),
        Ok(None) => crate::api::api_error(ApiError::new(
            actix_web::http::StatusCode::NOT_FOUND,
            "delivery_mark_unavailable",
            format!(
                "delivery mark is not published for {}",
                backend.public_symbol()
            ),
        )),
        Err(error) => crate::api::api_error(error),
    }
}

#[derive(Deserialize, Default)]
pub struct DeliveryQuery {
    #[serde(default, alias = "target")]
    pub symbol: Option<String>,
    #[serde(default, alias = "product")]
    pub target_id: Option<String>,
    #[serde(default, alias = "userId")]
    pub user_id: Option<u64>,
    #[serde(default)]
    pub before: Option<u64>,
    #[serde(default)]
    pub limit: Option<usize>,
}

fn resolve_query_backend(
    app: &DemoApp,
    query: &DeliveryQuery,
) -> Result<Arc<EngineBackend>, ApiError> {
    if let Some(symbol) = query
        .symbol
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return resolve_delivery_backend(app, symbol);
    }
    if let Some(target) = query
        .target_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return resolve_delivery_backend(app, target);
    }
    app.targets()
        .into_iter()
        .find(|backend| backend.product == Product::Delivery)
        .ok_or_else(|| ApiError::not_configured("no delivery target is configured"))
}

/// Positions for one user, reusing the perp `PositionView` JSON shape.
#[get("/delivery/v1/positions")]
pub async fn positions(app: Data<DemoApp>, query: Query<DeliveryQuery>) -> HttpResponse {
    let query = query.into_inner();
    let backend = match resolve_query_backend(&app, &query) {
        Ok(backend) => backend,
        Err(error) => return crate::api::api_error(error),
    };
    match app
        .perp_positions(backend.target_id(), query.user_id.unwrap_or(0))
        .await
    {
        Ok(positions) => HttpResponse::Ok().json(positions),
        Err(error) => crate::api::api_error(error),
    }
}

/// Delivery collateral account, reusing the desk `AssetsState` shape.
#[get("/delivery/v1/account")]
pub async fn account(app: Data<DemoApp>, query: Query<DeliveryQuery>) -> HttpResponse {
    let query = query.into_inner();
    let backend = match resolve_query_backend(&app, &query) {
        Ok(backend) => backend,
        Err(error) => return crate::api::api_error(error),
    };
    match app
        .assets(backend.target_id(), query.user_id.unwrap_or(0))
        .await
    {
        Ok(assets) => HttpResponse::Ok().json(assets),
        Err(error) => crate::api::api_error(error),
    }
}

/// Retained order history for one delivery user.
#[get("/delivery/v1/orders")]
pub async fn orders(app: Data<DemoApp>, query: Query<DeliveryQuery>) -> HttpResponse {
    let query = query.into_inner();
    let backend = match resolve_query_backend(&app, &query) {
        Ok(backend) => backend,
        Err(error) => return crate::api::api_error(error),
    };
    let user_id = query.user_id.unwrap_or(0);
    let before = query.before.unwrap_or(u64::MAX);
    let limit = query.limit.unwrap_or(100).clamp(1, 1_000);
    match backend.history_summaries(user_id, before, limit).await {
        Ok(rows) => {
            let rows: Vec<Value> = rows
                .into_iter()
                .map(|summary| {
                    json!({
                        "symbol": backend.public_symbol(),
                        "intentId": summary.intent_id.to_string(),
                        "orderId": summary.engine_sequence,
                        "clientOrderId": summary.client_order_id,
                        "price": summary.price,
                        "volume": summary.volume,
                        "filledVolume": summary.filled_volume,
                        "status": summary.status,
                        "side": if summary.side_buy { "buy" } else { "sell" },
                        "time": summary.engine_order.timestamp,
                        "product": "delivery",
                    })
                })
                .collect();
            HttpResponse::Ok().json(rows)
        }
        Err(error) => crate::api::api_error(error),
    }
}

/// Delivery settlement record and per-user settlement rows when present.
#[get("/delivery/v1/settlements")]
pub async fn settlements(app: Data<DemoApp>, query: Query<DeliveryQuery>) -> HttpResponse {
    let query = query.into_inner();
    let backend = match resolve_query_backend(&app, &query) {
        Ok(backend) => backend,
        Err(error) => return crate::api::api_error(error),
    };
    let Some(delivery) = backend.delivery() else {
        return crate::api::api_error(ApiError::new(
            actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
            "delivery_ledger_unavailable",
            format!(
                "delivery ledger is not configured for {}",
                backend.public_symbol()
            ),
        ));
    };
    let settlement = match delivery.settlement().await {
        Ok(settlement) => settlement,
        Err(error) => return crate::api::api_error(error),
    };
    let records = match delivery
        .settlement_records(query.limit.unwrap_or(100))
        .await
    {
        Ok(records) => records,
        Err(error) => return crate::api::api_error(error),
    };
    HttpResponse::Ok().json(json!({
        "symbol": backend.public_symbol(),
        "contract": delivery.contract_id(),
        "settlement": settlement,
        "records": records,
    }))
}

#[cfg(test)]
mod tests {
    use super::contract_phase;
    use matchengine_delivery_ledger::types::DeliveryContractStatus;

    #[test]
    fn ledger_terminal_status_overrides_stale_trading_metadata() {
        for (status, expected) in [
            (DeliveryContractStatus::Delisted, "delisted"),
            (DeliveryContractStatus::Settled, "settled"),
            (DeliveryContractStatus::Settling, "settling"),
            (DeliveryContractStatus::ExpiryHalt, "expiry_halt"),
            (DeliveryContractStatus::CloseOnly, "close_only"),
            (DeliveryContractStatus::Listed, "listed"),
        ] {
            assert_eq!(
                contract_phase("trading", Some(status), "TRADING"),
                expected,
                "{status:?}"
            );
        }
    }

    #[test]
    fn active_ledger_contract_keeps_target_admission_phases() {
        assert_eq!(
            contract_phase(
                "initializing",
                Some(DeliveryContractStatus::Trading),
                "TRADING"
            ),
            "initializing"
        );
        assert_eq!(
            contract_phase(
                "unavailable",
                Some(DeliveryContractStatus::Trading),
                "TRADING"
            ),
            "unavailable"
        );
        assert_eq!(
            contract_phase("closed", Some(DeliveryContractStatus::Trading), "TRADING"),
            "closed"
        );
        assert_eq!(
            contract_phase("trading", Some(DeliveryContractStatus::Trading), "TRADING"),
            "trading"
        );
    }

    #[test]
    fn expiry_time_gate_blocks_a_still_trading_ledger_status() {
        assert_eq!(
            contract_phase("trading", Some(DeliveryContractStatus::Trading), "SETTLING"),
            "settling"
        );
        assert_eq!(contract_phase("trading", None, "CLOSE_ONLY"), "close_only");
        assert_eq!(contract_phase("trading", None, "EXPIRED"), "expired");
    }

    #[test]
    fn fallback_phase_defaults_to_trading_only_without_a_gate() {
        assert_eq!(contract_phase("", None, ""), "trading");
        assert_eq!(contract_phase("trading", None, "TRADING"), "trading");
        assert_eq!(contract_phase("listed", None, "TRADING"), "listed");
    }
}
