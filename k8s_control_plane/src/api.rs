//! Manager API.
//!
//! This is the read/validate/plan surface a real manager would expose in front of the catalog.
//! It never mutates Kubernetes directly: the operator owns cluster mutation. The manager does
//! read node image caches and engine pods so the upgrade picker can list valid local images. The
//! demo adds two convenience endpoints (`/simulate`, `POST /bundles`) so the GUI can be exercised
//! without a cluster or a database.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post, put};
use axum::{Extension, Json, Router};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::backup;
use crate::bundle::ShardBundle;
use crate::crd::CrdKind;
use crate::dryrun::DryRunRequest;
use crate::error::ApiError;
use crate::model::dns_label;
use crate::model::{
    Cell, DeliveryLedgerRelease, DeliveryLedgerService, DeploymentState, LedgerService,
    MarketDataService, MarketDataServiceSpec, MarketHoursSpec, OptionLedgerRelease,
    OptionLedgerService, OrderSystem, PerpLedgerService, Release, ShardSymbolStatus,
    SymbolDeployment, SymbolRoute, SymbolShard, TradingSymbol, TradingTerminal,
};
use crate::options_plan;
use crate::provision::{self, CreateSymbolRequest};
use crate::reconcile::{
    Action, MarketDataObservation, MarketDataScenario, PlanStep, ProcessObservation, ReconcilePlan,
    Scenario, ShardObservation, summarize,
};
use crate::render::{
    Profile, RenderOptions, as_list, order_system_delivery_discovery_summary,
    order_system_options_discovery_summary, render_delivery_ledger_service, render_ledger_service,
    render_market_data_service, render_option_ledger_service, render_order_system,
    render_perp_ledger_service, render_shard, render_trading_terminal,
};
use crate::request_id;
use crate::store::{AuditEntry, Catalog, OperationRecord, Store, StoredIdempotency, now_epoch};
use crate::validate::{
    Report, per_pod_totals, shard_validation_scope, validate_bundle, validate_catalog,
    validate_symbol,
};

/// Options for the engine and ledger console reverse proxies.
#[derive(Debug, Clone, Default)]
pub struct ConsoleOptions {
    /// Dial this host instead of the pod's FQDN. Local demos set `127.0.0.1`; production leaves
    /// it unset and the manager resolves the headless-service DNS name in-cluster.
    pub host: Option<String>,
    /// Dial this host instead of `<name>-console.<namespace>.svc.cluster.local` for ledger
    /// consoles. Local demos and proxy tests set `127.0.0.1`.
    pub ledger_host: Option<String>,
    /// Dial this port instead of `apiPort + 2` for ledger consoles. Local demos and proxy
    /// tests use an explicit port.
    pub ledger_port: Option<u16>,
}

/// Build the manager router. The GUI is mounted at `/` and `/console`.
pub fn router(store: Arc<Store>) -> Router {
    router_with_options(store, ConsoleOptions::default())
}

/// Build the manager router with an explicit engine-console proxy setup.
pub fn router_with_options(store: Arc<Store>, console: ConsoleOptions) -> Router {
    let mutation_store = store.clone();
    Router::new()
        .route("/", get(crate::gui::index))
        .route("/console", get(crate::gui::index))
        .route("/console/", get(crate::gui::index))
        .route("/api/v1/health", get(health))
        .route("/api/v1/ready", get(ready))
        .route("/api/v1/operator/metrics", get(operator_metrics))
        .route("/api/v1/logs", get(pod_logs))
        .route("/api/v1/catalog", get(catalog))
        .route("/api/v1/backup-status", get(backup_status))
        .route("/api/v1/backup/runbook", get(backup_runbook))
        .route("/api/v1/images", get(images))
        .route("/api/v1/dry-run", post(dry_run))
        .route("/api/v1/cells", get(cells))
        .route("/api/v1/shards", get(shards).post(create_shard))
        .route(
            "/api/v1/shards/{name}",
            get(shard_detail).put(update_shard).delete(delete_shard),
        )
        .route("/api/v1/shards/{name}/upgrade", post(upgrade_shard))
        .route("/api/v1/shards/{name}/drop", post(drop_shard))
        .route("/api/v1/shards/{name}/pause", post(pause_shard))
        .route("/api/v1/shards/{name}/resume", post(resume_shard))
        .route("/api/v1/shards/{name}/manifests", get(manifests))
        .route(
            "/api/v1/shards/{name}/plan",
            get(shard_plan).post(post_plan),
        )
        .route("/api/v1/shards/{name}/simulate", post(simulate))
        .route(
            "/api/v1/shards/{name}/processes/{symbol}/pods/{pod}/console",
            get(console_index),
        )
        .route(
            "/api/v1/shards/{name}/processes/{symbol}/pods/{pod}/console/",
            get(console_index),
        )
        .route(
            "/api/v1/shards/{name}/processes/{symbol}/pods/{pod}/console/{*path}",
            any(console_proxy),
        )
        .route("/api/v1/symbols", get(symbols).post(create_symbol))
        .route(
            "/api/v1/symbols/{name}/market-hours",
            put(update_symbol_market_hours),
        )
        .route("/api/v1/symbols/{name}/migrate", post(migrate_symbol))
        .route("/api/v1/symbols/{name}/shutdown", post(shutdown_symbol))
        .route("/api/v1/symbols/{name}/start", post(start_symbol))
        .route("/api/v1/deployments", get(deployments))
        .route("/api/v1/routes", get(routes))
        .route(
            "/api/v1/market-data-services",
            get(market_data_services).post(create_market_data_service),
        )
        .route(
            "/api/v1/market-data-services/{name}",
            get(market_data_service_detail)
                .put(edit_market_data_service)
                .delete(delete_market_data_service),
        )
        .route(
            "/api/v1/market-data-services/{name}/manifests",
            get(market_data_manifests),
        )
        .route(
            "/api/v1/market-data-services/{name}/symbols",
            get(market_data_live_symbols),
        )
        .route(
            "/api/v1/market-data-services/{name}/upgrade",
            post(upgrade_market_data),
        )
        .route(
            "/api/v1/market-data-services/{name}/rollback",
            post(rollback_market_data),
        )
        .route(
            "/api/v1/market-data-services/{name}/scale",
            post(scale_market_data),
        )
        .route(
            "/api/v1/market-data-services/{name}/plan",
            get(market_data_plan).post(post_market_data_plan),
        )
        .route(
            "/api/v1/order-systems",
            get(order_systems).post(create_order_system),
        )
        .route(
            "/api/v1/order-systems/{name}",
            get(order_system_detail)
                .put(update_order_system)
                .delete(delete_order_system),
        )
        .route(
            "/api/v1/order-systems/{name}/manifests",
            get(order_system_manifests),
        )
        .route(
            "/api/v1/order-systems/{name}/upgrade",
            post(upgrade_order_system),
        )
        .route(
            "/api/v1/order-systems/{name}/start",
            post(start_order_system),
        )
        .route(
            "/api/v1/order-systems/{name}/pause",
            post(pause_order_system),
        )
        .route(
            "/api/v1/ledger-services",
            get(ledger_services).post(create_ledger_service),
        )
        .route(
            "/api/v1/ledger-services/{name}",
            get(ledger_service_detail)
                .put(update_ledger_service)
                .delete(delete_ledger_service),
        )
        .route(
            "/api/v1/ledger-services/{name}/console",
            get(ledger_console_index),
        )
        .route(
            "/api/v1/ledger-services/{name}/console/",
            get(ledger_console_index),
        )
        .route(
            "/api/v1/ledger-services/{name}/console/{*path}",
            any(ledger_console_proxy),
        )
        .route(
            "/api/v1/ledger-services/{name}/manifests",
            get(ledger_service_manifests),
        )
        .route(
            "/api/v1/ledger-services/{name}/scale",
            post(scale_ledger_service),
        )
        .route(
            "/api/v1/ledger-services/{name}/upgrade",
            post(upgrade_ledger_service),
        )
        .route(
            "/api/v1/ledger-services/{name}/rollback",
            post(rollback_ledger_service),
        )
        .route(
            "/api/v1/perp-ledger-services",
            get(perp_ledger_services).post(create_perp_ledger_service),
        )
        .route(
            "/api/v1/perp-ledger-services/{name}",
            get(perp_ledger_service_detail)
                .put(update_perp_ledger_service)
                .delete(delete_perp_ledger_service),
        )
        .route(
            "/api/v1/perp-ledger-services/{name}/console",
            get(perp_ledger_console_index),
        )
        .route(
            "/api/v1/perp-ledger-services/{name}/console/",
            get(perp_ledger_console_index),
        )
        .route(
            "/api/v1/perp-ledger-services/{name}/console/{*path}",
            any(perp_ledger_console_proxy),
        )
        .route(
            "/api/v1/perp-ledger-services/{name}/manifests",
            get(perp_ledger_service_manifests),
        )
        .route(
            "/api/v1/perp-ledger-services/{name}/upgrade",
            post(upgrade_perp_ledger_service),
        )
        .route(
            "/api/v1/perp-ledger-services/{name}/rollback",
            post(rollback_perp_ledger_service),
        )
        .route(
            "/api/v1/delivery-ledger-services",
            get(delivery_ledger_services).post(create_delivery_ledger_service),
        )
        .route(
            "/api/v1/delivery-ledger-services/{name}",
            get(delivery_ledger_service_detail)
                .put(update_delivery_ledger_service)
                .delete(delete_delivery_ledger_service),
        )
        .route(
            "/api/v1/delivery-ledger-services/{name}/console",
            get(delivery_ledger_console_index),
        )
        .route(
            "/api/v1/delivery-ledger-services/{name}/console/",
            get(delivery_ledger_console_index),
        )
        .route(
            "/api/v1/delivery-ledger-services/{name}/console/{*path}",
            any(delivery_ledger_console_proxy),
        )
        .route(
            "/api/v1/delivery-ledger-services/{name}/manifests",
            get(delivery_ledger_service_manifests),
        )
        .route(
            "/api/v1/delivery-ledger-services/{name}/contracts/{contract}/close",
            post(close_delivery_contract),
        )
        .route(
            "/api/v1/delivery-ledger-services/{name}/pause",
            post(pause_delivery_ledger_service),
        )
        .route(
            "/api/v1/delivery-ledger-services/{name}/resume",
            post(resume_delivery_ledger_service),
        )
        .route(
            "/api/v1/delivery-ledger-services/{name}/upgrade",
            post(upgrade_delivery_ledger_service),
        )
        .route(
            "/api/v1/delivery-ledger-services/{name}/rollback",
            post(rollback_delivery_ledger_service),
        )
        .route(
            "/api/v1/option-ledger-services",
            get(option_ledger_services).post(create_option_ledger_service),
        )
        .route(
            "/api/v1/option-ledger-services/{name}",
            get(option_ledger_service_detail)
                .put(update_option_ledger_service)
                .delete(delete_option_ledger_service),
        )
        .route(
            "/api/v1/option-ledger-services/{name}/console",
            get(option_ledger_console_index),
        )
        .route(
            "/api/v1/option-ledger-services/{name}/console/",
            get(option_ledger_console_index),
        )
        .route(
            "/api/v1/option-ledger-services/{name}/console/{*path}",
            any(option_ledger_console_proxy),
        )
        .route(
            "/api/v1/option-ledger-services/{name}/contracts",
            get(option_ledger_service_contracts),
        )
        .route(
            "/api/v1/option-ledger-services/{name}/manifests",
            get(option_ledger_service_manifests),
        )
        .route(
            "/api/v1/option-ledger-services/{name}/plan",
            get(option_ledger_service_plan),
        )
        .route(
            "/api/v1/option-ledger-services/{name}/chains/{date}/close",
            post(close_option_chain_date),
        )
        .route(
            "/api/v1/option-ledger-services/{name}/pause",
            post(pause_option_ledger_service),
        )
        .route(
            "/api/v1/option-ledger-services/{name}/resume",
            post(resume_option_ledger_service),
        )
        .route(
            "/api/v1/option-ledger-services/{name}/scale",
            post(scale_option_ledger_service),
        )
        .route(
            "/api/v1/option-ledger-services/{name}/upgrade",
            post(upgrade_option_ledger_service),
        )
        .route(
            "/api/v1/option-ledger-services/{name}/rollback",
            post(rollback_option_ledger_service),
        )
        .route(
            "/api/v1/trading-terminals",
            get(trading_terminals).post(create_trading_terminal),
        )
        .route(
            "/api/v1/trading-terminals/{name}",
            get(trading_terminal_detail)
                .put(update_trading_terminal)
                .delete(delete_trading_terminal),
        )
        .route(
            "/api/v1/trading-terminals/{name}/manifests",
            get(trading_terminal_manifests),
        )
        .route(
            "/api/v1/trading-terminals/{name}/upgrade",
            post(upgrade_trading_terminal),
        )
        .route(
            "/api/v1/trading-terminals/{name}/rollback",
            post(rollback_trading_terminal),
        )
        .route("/api/v1/search", get(global_search))
        .route("/api/v1/operations", get(operations_list))
        .route("/api/v1/operations/{id}", get(operation_detail))
        .route("/api/v1/operations/{id}/events", get(operation_events))
        .route("/api/v1/validate", get(validate))
        .route("/api/v1/bundles", post(upsert_bundle))
        .route("/api/v1/audit", get(audit))
        .route("/api/v1/audit/export", get(audit_export))
        .fallback(api_not_found)
        .method_not_allowed_fallback(api_method_not_allowed)
        .layer(axum::middleware::from_fn_with_state(
            mutation_store,
            mutation_guard,
        ))
        .layer(axum::middleware::from_fn(request_context))
        .layer(Extension(console))
        .with_state(store)
}

async fn api_not_found(request: Request) -> ApiError {
    ApiError::not_found(
        "not_found",
        format!(
            "no API route for {} {}",
            request.method(),
            request.uri().path()
        ),
    )
}

async fn api_method_not_allowed(request: Request) -> ApiError {
    ApiError::new(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        format!(
            "method {} is not allowed for {}",
            request.method(),
            request.uri().path()
        ),
    )
}

/// Rejects browser cross-origin mutations. Non-browser clients without an
/// `Origin`/`Sec-Fetch-Site` header keep working (curl, CLI, probes); a browser
/// mutation must name the same host it was served from.
fn origin_allowed(request: &Request) -> bool {
    if let Some(site) = request
        .headers()
        .get("sec-fetch-site")
        .and_then(|value| value.to_str().ok())
        && site.eq_ignore_ascii_case("cross-site")
    {
        return false;
    }
    let Some(origin) = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    else {
        return true;
    };
    if origin == "null" {
        return false;
    }
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .or_else(|| {
            request
                .headers()
                .get("x-forwarded-host")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split(',').next())
                .map(str::trim)
        });
    let Some(host) = host else {
        return false;
    };
    let origin_host = origin
        .split_once("://")
        .map_or(origin, |(_, rest)| rest)
        .split('/')
        .next()
        .unwrap_or(origin);
    origin_host.eq_ignore_ascii_case(host)
}

fn precondition_value(headers: &HeaderMap, query: Option<&str>) -> Option<String> {
    if let Some(value) = headers
        .get(header::IF_MATCH)
        .or_else(|| headers.get("x-resource-version"))
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let value = value.trim_start_matches("W/").trim_matches('"').trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    query.and_then(|query| {
        query.split('&').find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            if key == "resourceVersion" || key == "resource_version" {
                let value = value.trim_matches('"');
                (!value.is_empty()).then(|| value.to_string())
            } else {
                None
            }
        })
    })
}

fn precondition_target(path: &str) -> Option<(CrdKind, String)> {
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    if segments.len() < 4 || segments[0] != "api" || segments[1] != "v1" {
        return None;
    }
    let kind = match segments[2] {
        "cells" => CrdKind::Cell,
        "shards" => CrdKind::Shard,
        "symbols" => CrdKind::Symbol,
        "deployments" => CrdKind::Deployment,
        "routes" => CrdKind::Route,
        "market-data-services" => CrdKind::MarketData,
        "order-systems" => CrdKind::OrderSystem,
        "ledger-services" => CrdKind::LedgerService,
        "perp-ledger-services" => CrdKind::PerpLedgerService,
        "delivery-ledger-services" => CrdKind::DeliveryLedgerService,
        "option-ledger-services" => CrdKind::OptionLedgerService,
        "trading-terminals" => CrdKind::TradingTerminal,
        _ => return None,
    };
    let name = segments[3].trim();
    if name.is_empty() {
        return None;
    }
    Some((kind, name.to_string()))
}

/// Mutation middleware: creates one operation resource per manager API
/// mutation, enforces `Idempotency-Key` replay/conflict semantics, and checks
/// optional `If-Match` / `X-Resource-Version` / `?resourceVersion=` optimistic
/// concurrency preconditions before the handler runs.
async fn mutation_guard(
    State(store): State<Arc<Store>>,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    let method = request.method().clone();
    let mutation = matches!(
        method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    );
    let path = request.uri().path().to_string();
    if !mutation || !path.starts_with("/api/") || path.contains("/console") {
        return next.run(request).await;
    }
    let path_and_query = request
        .uri()
        .path_and_query()
        .map(|value| value.as_str().to_string())
        .unwrap_or_else(|| path.clone());
    let request_id = request
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let actor = attribution_header(
        request.headers(),
        &["x-actor", "x-forwarded-user", "x-auth-request-user"],
        128,
    );

    let expected_precondition = precondition_value(request.headers(), request.uri().query());
    let idempotency_key_header = request
        .headers()
        .get("idempotency-key")
        .or_else(|| request.headers().get("x-idempotency-key"))
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if let Some(key) = &idempotency_key_header
        && !request_id::valid_text(key, 128)
    {
        return ApiError::bad_request(
            "invalid_idempotency_key",
            "Idempotency-Key must be a bounded printable value of at most 128 bytes",
        )
        .into_response();
    }
    let _request_guard = if expected_precondition.is_some() || idempotency_key_header.is_some() {
        Some(store.lock_request_guard().await)
    } else {
        None
    };
    if let Some(expected) = expected_precondition
        && expected != "*"
        && let Some((kind, name)) = precondition_target(&path)
        && let Some(current) = store.object_resource_version(kind, "", &name)
    {
        let current = current.trim_matches('"').to_string();
        if current != expected {
            return ApiError::conflict(
                "resource_version_conflict",
                format!(
                    "resourceVersion mismatch for {name}: expected {expected}, current {current}"
                ),
            )
            .into_response();
        }
    }

    let mut request = request;
    let mut fingerprint = String::new();
    let mut idempotency_key = String::new();
    if let Some(key) = idempotency_key_header {
        let (parts, body) = request.into_parts();
        let bytes = match axum::body::to_bytes(body, 2 * 1024 * 1024).await {
            Ok(bytes) => bytes,
            Err(error) => {
                return ApiError::bad_request(
                    "invalid_request_body",
                    format!("cannot read request body: {error}"),
                )
                .into_response();
            }
        };
        let mut hasher = blake3::Hasher::new();
        hasher.update(method.as_str().as_bytes());
        hasher.update(b" ");
        hasher.update(path_and_query.as_bytes());
        hasher.update(b"\0");
        hasher.update(&bytes);
        fingerprint = hasher.finalize().to_hex().to_string();
        idempotency_key = key;
        if let Some(stored) =
            store.cached_idempotent(method.as_str(), &path_and_query, &idempotency_key)
        {
            if stored.fingerprint != fingerprint {
                return ApiError::conflict(
                    "idempotency_key_conflict",
                    "Idempotency-Key was already used with a different request body or path",
                )
                .into_response();
            }
            let status =
                StatusCode::from_u16(stored.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            let mut response = (status, Json(stored.body)).into_response();
            if let Ok(value) = HeaderValue::from_str(&stored.operation_id) {
                response
                    .headers_mut()
                    .insert(HeaderName::from_static("x-operation-id"), value);
            }
            response.headers_mut().insert(
                HeaderName::from_static("idempotency-replayed"),
                HeaderValue::from_static("true"),
            );
            return response;
        }
        request = Request::from_parts(parts, Body::from(bytes));
    }

    let operation = store.start_operation(
        &request_id,
        &idempotency_key,
        method.as_str(),
        &path_and_query,
        &actor,
    );
    if let Ok(value) = HeaderValue::from_str(&operation.id) {
        request
            .headers_mut()
            .insert(HeaderName::from_static("x-operation-id"), value);
    }
    let response = next.run(request).await;
    let status = response.status();
    let (mut parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, 4 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let body_value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    store.finish_operation(
        &operation.id,
        status.as_u16(),
        &body_value,
        !status.is_success(),
    );
    if !idempotency_key.is_empty() {
        store.store_idempotent(
            method.as_str(),
            &path_and_query,
            &idempotency_key,
            StoredIdempotency {
                fingerprint,
                status: status.as_u16(),
                body: body_value,
                operation_id: operation.id.clone(),
            },
        );
    }
    if let Ok(value) = HeaderValue::from_str(&operation.id) {
        parts
            .headers
            .insert(HeaderName::from_static("x-operation-id"), value);
    }
    Response::from_parts(parts, Body::from(bytes))
}

/// Adds the request correlation ID, baseline browser headers, request logging
/// and the cross-origin mutation guard.
///
/// The ID is accepted from `X-Request-ID` (or `X-Correlation-ID`) when it is
/// bounded and header-safe, otherwise generated. It is inserted into the
/// inbound headers so console proxies forward it, echoed on the response, put
/// in error bodies and audit entries, and included in the request log.
async fn request_context(mut request: Request, next: axum::middleware::Next) -> Response {
    let incoming = request
        .headers()
        .get("x-request-id")
        .or_else(|| request.headers().get("x-correlation-id"))
        .and_then(|value| value.to_str().ok())
        .filter(|value| request_id::valid(value))
        .map(str::to_owned);
    let id = incoming.unwrap_or_else(request_id::generate);
    let header_value = HeaderValue::from_str(&id)
        .unwrap_or_else(|_| HeaderValue::from_static("invalid-request-id"));
    let header_name = HeaderName::from_static("x-request-id");
    request
        .headers_mut()
        .insert(header_name.clone(), header_value.clone());

    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let context = request_id::RequestContext {
        request_id: id.clone(),
        actor: attribution_header(
            request.headers(),
            &["x-actor", "x-forwarded-user", "x-auth-request-user"],
            128,
        ),
        reason: attribution_header(
            request.headers(),
            &["x-audit-reason", "x-operator-reason", "x-reason"],
            512,
        ),
        operation_id: attribution_header(request.headers(), &["x-operation-id"], 128),
        approval_id: attribution_header(request.headers(), &["x-approval-id"], 128),
        method: method.to_string(),
        path: path.clone(),
    };
    let mutation = matches!(
        method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    );
    let started = Instant::now();

    let mut response = if mutation && path.starts_with("/api/") && !origin_allowed(&request) {
        (
            StatusCode::FORBIDDEN,
            Json(crate::error::ErrorBody::new(
                "cross_origin_mutation",
                "cross-origin mutation refused",
                id.clone(),
            )),
        )
            .into_response()
    } else {
        request_id::scope_context(context, next.run(request)).await
    };

    // Framework rejections (malformed JSON, missing query parameters, wrong
    // Content-Type, unknown route, wrong method) are plain-text responses by
    // default. Wrap every non-JSON manager API error in the shared envelope so
    // clients always see `error`/`message`/`requestId`/`issues`. Console proxy
    // responses are pass-through and keep their upstream content type.
    if path.starts_with("/api/")
        && !path.contains("/console")
        && (response.status().is_client_error() || response.status().is_server_error())
        && !response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("application/json"))
    {
        response = wrap_plain_error(response, &id).await;
    }

    apply_security_headers(&mut response);
    response.headers_mut().insert(header_name, header_value);
    let status = response.status();
    let latency_ms = started.elapsed().as_millis() as u64;
    if path == "/api/v1/health" && status.is_success() {
        tracing::debug!(
            request_id = %id,
            method = %method,
            path = %path,
            status = status.as_u16(),
            latency_ms,
            "manager request"
        );
    } else {
        tracing::info!(
            request_id = %id,
            method = %method,
            path = %path,
            status = status.as_u16(),
            latency_ms,
            "manager request"
        );
    }
    response
}

fn is_mutating_method(method: &Method) -> bool {
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

fn console_action_slug(prefix: &str, path: &str) -> String {
    let normalized = path
        .trim_matches('/')
        .replace(['/', '.', '_'], "-")
        .to_ascii_lowercase();
    if normalized.is_empty() {
        format!("{prefix}-action")
    } else {
        format!("{prefix}-{normalized}")
    }
}

fn audit_body_preview(bytes: &[u8]) -> Value {
    const MAX_JSON_BYTES: usize = 64 * 1024;
    const MAX_TEXT_BYTES: usize = 4096;
    if bytes.len() <= MAX_JSON_BYTES
        && let Ok(value) = serde_json::from_slice::<Value>(bytes)
    {
        return value;
    }
    let end = bytes.len().min(MAX_TEXT_BYTES);
    let mut text = String::from_utf8_lossy(&bytes[..end]).into_owned();
    if bytes.len() > end {
        text.push_str(&format!("… ({} bytes total)", bytes.len()));
    }
    Value::String(text)
}

struct ConsoleActionAudit<'a> {
    action: &'a str,
    target: &'a str,
    detail: String,
    method: &'a Method,
    path: &'a str,
    request_body: &'a [u8],
    status: StatusCode,
    response_body: &'a [u8],
}

async fn record_console_action(
    store: &Store,
    entry: ConsoleActionAudit<'_>,
) -> Result<(), ApiError> {
    let request_value = audit_body_preview(entry.request_body);
    let response_value = audit_body_preview(entry.response_body);
    let before = json!({
        "method": entry.method.as_str(),
        "path": entry.path,
        "request": request_value,
    });
    let after = json!({
        "status": entry.status.as_u16(),
        "response": response_value,
    });
    let diff = json!({
        "remote": true,
        "request": request_value,
        "response": response_value,
    });
    store
        .record_audit(crate::store::AuditRecord {
            actor: "api",
            action: entry.action,
            target: entry.target,
            detail: entry.detail,
            before,
            after,
            diff,
        })
        .await
}

fn attribution_header(headers: &HeaderMap, names: &[&str], max_len: usize) -> String {
    for name in names {
        if let Some(value) = headers
            .get(*name)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| request_id::valid_text(value, max_len))
        {
            return value.to_string();
        }
    }
    String::new()
}

async fn wrap_plain_error(response: Response, request_id: &str) -> Response {
    let status = response.status();
    let code = crate::error::status_code(status);
    let mut headers = response.headers().clone();
    let body = response
        .into_body()
        .collect()
        .await
        .map(|collected| collected.to_bytes())
        .unwrap_or_default();
    let detail = String::from_utf8_lossy(&body);
    let detail = detail.trim();
    let message = if detail.is_empty() {
        status
            .canonical_reason()
            .unwrap_or("request failed")
            .to_string()
    } else {
        detail.chars().take(2048).collect()
    };
    let mut wrapped = Json(crate::error::ErrorBody::new(code, message, request_id)).into_response();
    *wrapped.status_mut() = status;
    headers.remove(header::CONTENT_LENGTH);
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    *wrapped.headers_mut() = headers;
    wrapped
}

fn apply_security_headers(response: &mut Response) {
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("geolocation=(), microphone=(), camera=()"),
    );
}

async fn health_snapshot(store: &Store) -> Value {
    let catalog = store.snapshot();
    let report = validate_catalog(&catalog);
    let runtime = store.runtime_health(&catalog).await;
    let validation = crate::store::HealthComponent::new(
        if report.is_ok() { "ok" } else { "degraded" },
        if report.is_ok() {
            format!("catalog valid with {} warning(s)", report.warnings.len())
        } else {
            format!(
                "catalog has {} error(s) and {} warning(s)",
                report.errors.len(),
                report.warnings.len()
            )
        },
    )
    .with_field("errors", report.errors.len())
    .with_field("warnings", report.warnings.len());
    let ready = report.is_ok()
        && !runtime.kubernetes_api.is_fatal()
        && !runtime.crd_watches.is_fatal()
        && !runtime.operator.is_fatal()
        && !runtime.backup.is_fatal();
    json!({
        "status": if ready { "ok" } else { "degraded" },
        "ready": ready,
        "version": env!("CARGO_PKG_VERSION"),
        "store": store.mode(),
        "cell": if catalog.cells.len() == 1 {
            catalog.cells.keys().next().cloned()
        } else {
            None
        },
        "counts": counts(&catalog),
        "errors": report.errors.len(),
        "warnings": report.warnings.len(),
        "components": {
            "validation": validation,
            "kubernetesApi": runtime.kubernetes_api,
            "crdWatches": runtime.crd_watches,
            "operator": runtime.operator,
            "backup": runtime.backup,
        },
        "links": runtime.links,
    })
}

async fn health(State(store): State<Arc<Store>>) -> Json<Value> {
    Json(health_snapshot(&store).await)
}

async fn ready(State(store): State<Arc<Store>>) -> (StatusCode, Json<Value>) {
    let snapshot = health_snapshot(&store).await;
    let status = if snapshot["ready"].as_bool() == Some(true) {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, Json(snapshot))
}

async fn operator_metrics(State(store): State<Arc<Store>>) -> Result<Response, ApiError> {
    let text = store.operator_metrics().await?;
    Ok((
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        text,
    )
        .into_response())
}

#[derive(Debug, Default, Deserialize)]
struct LogsQuery {
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    pod: Option<String>,
    #[serde(default)]
    container: Option<String>,
    #[serde(default)]
    tail: Option<usize>,
}

async fn pod_logs(
    State(store): State<Arc<Store>>,
    Query(query): Query<LogsQuery>,
) -> Result<Response, ApiError> {
    let pod = query.pod.as_deref().map(str::trim).unwrap_or_default();
    if pod.is_empty() {
        return Err(ApiError::bad_request(
            "logs_query",
            "pass ?pod=<pod-name>[&namespace=...&container=...&tail=200]",
        ));
    }
    let namespace = query
        .namespace
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            let catalog = store.snapshot();
            catalog
                .cells
                .values()
                .next()
                .map(|cell| cell.namespace.clone())
        })
        .unwrap_or_default();
    let tail = query.tail.unwrap_or(200).clamp(1, 2000);
    let text = store
        .pod_logs(&namespace, pod, query.container.as_deref(), tail)
        .await?;
    Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response())
}

#[derive(Debug, Default, Deserialize)]
struct BackupStatusQuery {
    #[serde(default)]
    shard: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

fn validate_backup_target(
    catalog: &Catalog,
    kind: backup::BackupTargetKind,
    name: &str,
) -> Result<(), ApiError> {
    let exists = match kind {
        backup::BackupTargetKind::Shard => catalog.shards.contains_key(name),
        backup::BackupTargetKind::Ledger => catalog.ledger_services.contains_key(name),
        backup::BackupTargetKind::PerpLedger => catalog.perp_ledger_services.contains_key(name),
        backup::BackupTargetKind::OptionLedger => catalog.option_ledger_services.contains_key(name),
        backup::BackupTargetKind::DeliveryLedger => {
            catalog.delivery_ledger_services.contains_key(name)
        }
    };
    if exists {
        return Ok(());
    }
    let (code, label) = match kind {
        backup::BackupTargetKind::Shard => ("shard_not_found", "shard"),
        backup::BackupTargetKind::Ledger => ("ledger_service_not_found", "ledger service"),
        backup::BackupTargetKind::PerpLedger => {
            ("perp_ledger_service_not_found", "perp ledger service")
        }
        backup::BackupTargetKind::OptionLedger => {
            ("option_ledger_service_not_found", "option ledger service")
        }
        backup::BackupTargetKind::DeliveryLedger => (
            "delivery_ledger_service_not_found",
            "delivery ledger service",
        ),
    };
    Err(ApiError::not_found(code, format!("unknown {label} {name}")))
}

/// Latest backup and signed restore drill published by the backup/status Jobs.
///
/// Accepts legacy `?shard=<name>` or `?kind=<shard|ledger|perp-ledger|option-ledger|delivery-ledger>&name=<name>`.
async fn backup_status(
    State(store): State<Arc<Store>>,
    Query(query): Query<BackupStatusQuery>,
) -> Result<Json<backup::BackupStatusView>, ApiError> {
    let kind = match query.kind.as_deref() {
        Some(value) => backup::BackupTargetKind::from_query(value).ok_or_else(|| {
            ApiError::bad_request(
                "backup_status_kind",
                "kind must be one of shard, ledger, perp-ledger, option-ledger or delivery-ledger",
            )
        })?,
        None => backup::BackupTargetKind::Shard,
    };
    let name = match (query.name.as_deref(), query.shard.as_deref()) {
        (Some(name), Some(shard)) if name.trim() != shard.trim() => {
            return Err(ApiError::bad_request(
                "backup_status_query",
                "pass only one target name: name and shard conflict",
            ));
        }
        (Some(name), _) | (_, Some(name)) => name.trim().to_string(),
        (None, None) => {
            return Err(ApiError::bad_request(
                "backup_status_query",
                "pass ?kind=<kind>&name=<target> or legacy ?shard=<name>",
            ));
        }
    };
    if name.is_empty() {
        return Err(ApiError::bad_request(
            "backup_status_query",
            "backup target name must not be empty",
        ));
    }
    let catalog = store.snapshot();
    validate_backup_target(&catalog, kind, &name)?;
    let record = store.backup_status(&name).await?;
    let mut view =
        backup::view_backup_status_for(kind.as_str(), &name, record.as_ref(), now_epoch());
    view.source = format!(
        "{}/{}#{}",
        store.backup_status_namespace(),
        backup::BACKUP_STATUS_CONFIGMAP,
        name
    );
    Ok(Json(view))
}

#[derive(Debug, Default, Deserialize)]
struct BackupRunbookQuery {
    /// `runbook` (default) or `recovery` for the backup/restore implementation guide.
    #[serde(default)]
    doc: Option<String>,
}

/// Read-only backup/verify/drill runbook content served for the GUI backup views.
async fn backup_runbook(Query(query): Query<BackupRunbookQuery>) -> Response {
    let doc = query
        .doc
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase);
    let body = match doc.as_deref() {
        Some("recovery" | "raft" | "restore") => {
            include_str!("../../docs/RAFT_BACKUP_RESTORE.md")
        }
        _ => include_str!("../../docs/RUNBOOK.md"),
    };
    (
        [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
        body,
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImagesQuery {
    #[serde(default)]
    shard: Option<String>,
    #[serde(default)]
    market_data_service: Option<String>,
    #[serde(default)]
    order_system: Option<String>,
    #[serde(default)]
    ledger_service: Option<String>,
    #[serde(default)]
    perp_ledger_service: Option<String>,
    #[serde(default)]
    delivery_ledger_service: Option<String>,
    #[serde(default)]
    option_ledger_service: Option<String>,
    #[serde(default)]
    trading_terminal: Option<String>,
}

/// Images the engine, market-data, order-system or terminal upgrade picker can offer.
///
/// The CRD backend also lists node-cached images and running workload pods (read-only). Other
/// backends return the references recorded in the catalog.
async fn images(
    State(store): State<Arc<Store>>,
    Query(query): Query<ImagesQuery>,
) -> Result<Json<Value>, ApiError> {
    let selectors = [
        query.shard.is_some(),
        query.market_data_service.is_some(),
        query.order_system.is_some(),
        query.ledger_service.is_some(),
        query.perp_ledger_service.is_some(),
        query.delivery_ledger_service.is_some(),
        query.option_ledger_service.is_some(),
        query.trading_terminal.is_some(),
    ];
    if selectors.iter().filter(|selected| **selected).count() > 1 {
        return Err(ApiError::bad_request(
            "images_query",
            "pass only one of shard, marketDataService, orderSystem, ledgerService, perpLedgerService, deliveryLedgerService, optionLedgerService or tradingTerminal",
        ));
    }
    let inventory = match (
        query.shard.as_deref(),
        query.market_data_service.as_deref(),
        query.order_system.as_deref(),
        query.ledger_service.as_deref(),
        query.perp_ledger_service.as_deref(),
        query.delivery_ledger_service.as_deref(),
        query.option_ledger_service.as_deref(),
        query.trading_terminal.as_deref(),
    ) {
        (_, Some(name), _, _, _, _, _, _) => store.available_market_data_images(name).await?,
        (_, _, Some(name), _, _, _, _, _) => store.available_order_system_images(name).await?,
        (_, _, _, Some(name), _, _, _, _) => store.available_ledger_service_images(name).await?,
        (_, _, _, _, Some(name), _, _, _) => {
            store.available_perp_ledger_service_images(name).await?
        }
        (_, _, _, _, _, Some(name), _, _) => {
            store.available_delivery_ledger_service_images(name).await?
        }
        (_, _, _, _, _, _, Some(name), _) => {
            store.available_option_ledger_service_images(name).await?
        }
        (_, _, _, _, _, _, _, Some(name)) => store.available_trading_terminal_images(name).await?,
        (shard, None, None, None, None, None, None, None) => store.available_images(shard).await?,
    };
    Ok(Json(json!(inventory)))
}

fn counts(catalog: &Catalog) -> Value {
    let active_processes = catalog
        .deployments
        .values()
        .filter(|deployment| deployment.spec.desired_state != DeploymentState::Disabled)
        .count();
    json!({
        "cells": catalog.cells.len(),
        "shards": catalog.shards.len(),
        "symbols": catalog.symbols.len(),
        "deployments": catalog.deployments.len(),
        "routes": catalog.routes.len(),
        "marketDataServices": catalog.market_data_services.len(),
        "orderSystems": catalog.order_systems.len(),
        "ledgerServices": catalog.ledger_services.len(),
        "perpLedgerServices": catalog.perp_ledger_services.len(),
        "deliveryLedgerServices": catalog.delivery_ledger_services.len(),
        "optionLedgerServices": catalog.option_ledger_services.len(),
        "tradingTerminals": catalog.trading_terminals.len(),
        "processes": active_processes,
    })
}

async fn catalog(State(store): State<Arc<Store>>) -> Json<Value> {
    let catalog = store.snapshot();
    let report = validate_catalog(&catalog);
    Json(catalog_value(&catalog, &report))
}

fn catalog_value(catalog: &Catalog, report: &Report) -> Value {
    json!({
        "cells": catalog.cells,
        "shards": catalog.shards,
        "symbols": catalog.symbols,
        "symbolLabels": catalog.symbol_labels(),
        "deployments": catalog.deployments,
        "routes": catalog.routes,
        "marketDataServices": catalog.market_data_services,
        "orderSystems": catalog.order_systems,
        "ledgerServices": catalog.ledger_services,
        "perpLedgerServices": catalog.perp_ledger_services,
        "deliveryLedgerServices": catalog.delivery_ledger_services,
        "tradingTerminals": catalog.trading_terminals,
        "counts": counts(catalog),
        "validation": report,
    })
}

/// Common query parameters accepted by every list endpoint for server-side
/// search, filtering, grouping and paging. Clients that pass none keep the
/// historical full-list behavior (bounded by the default page size).
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListQuery {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    page: Option<usize>,
    #[serde(default)]
    page_size: Option<usize>,
    #[serde(default)]
    phase: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    family: Option<String>,
    #[serde(default)]
    expiry: Option<String>,
    #[serde(default, alias = "groupBy")]
    group: Option<String>,
}

fn list_limit(query: &ListQuery) -> usize {
    query
        .limit
        .or(query.page_size)
        .unwrap_or(200)
        .clamp(1, 1000)
}

fn list_offset(query: &ListQuery, limit: usize) -> usize {
    query
        .page
        .map(|page| page.saturating_mul(limit))
        .unwrap_or_else(|| query.offset.unwrap_or(0))
}

fn search_tokens(query: &ListQuery) -> Vec<String> {
    query
        .q
        .as_deref()
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .filter(|token| !token.is_empty())
        .collect()
}

fn matches_tokens(tokens: &[String], haystack: &str) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let haystack = haystack.to_ascii_lowercase();
    tokens.iter().all(|token| haystack.contains(token))
}

fn optional_filter_matches(filter: &Option<String>, value: &str) -> bool {
    filter
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_none_or(|expected| value.eq_ignore_ascii_case(expected))
}

fn paged_list(
    items: Vec<Value>,
    query: &ListQuery,
    mut groups: BTreeMap<String, BTreeMap<String, usize>>,
) -> Value {
    let total = items.len();
    let limit = list_limit(query);
    let offset = list_offset(query, limit).min(total);
    let page_items: Vec<Value> = items.into_iter().skip(offset).take(limit).collect();
    let has_more = offset + page_items.len() < total;
    if let Some(group) = query
        .group
        .as_deref()
        .map(str::trim)
        .filter(|g| !g.is_empty())
    {
        groups.insert(
            "group".to_string(),
            BTreeMap::from([(group.to_string(), total)]),
        );
    }
    json!({
        "items": page_items,
        "total": total,
        "offset": offset,
        "limit": limit,
        "hasMore": has_more,
        "nextOffset": has_more.then_some(offset + limit),
        "groups": groups,
    })
}

fn count_group(groups: &mut BTreeMap<String, BTreeMap<String, usize>>, kind: &str, key: &str) {
    *groups
        .entry(kind.to_string())
        .or_default()
        .entry(key.to_string())
        .or_default() += 1;
}

async fn cells(State(store): State<Arc<Store>>) -> Json<Value> {
    let catalog = store.snapshot();
    let report = validate_catalog(&catalog);
    Json(json!({
        "items": catalog.cells.values().collect::<Vec<_>>(),
        "validation": report,
    }))
}

async fn shards(State(store): State<Arc<Store>>, Query(query): Query<ListQuery>) -> Json<Value> {
    let catalog = store.snapshot();
    let report = validate_catalog(&catalog);
    let tokens = search_tokens(&query);
    let mut groups: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut items = Vec::new();
    for shard in catalog.shards.values() {
        let all_deployments = catalog.shard_deployments(&shard.name);
        let deployments: Vec<&SymbolDeployment> = all_deployments
            .iter()
            .copied()
            .filter(|d| d.spec.desired_state != DeploymentState::Disabled)
            .collect();
        let symbols: Vec<String> = deployments
            .iter()
            .map(|d| d.spec.symbol_ref.clone())
            .collect();
        let phase = if shard.spec.paused {
            "Paused".to_string()
        } else {
            format!("{:?}", shard.status.phase)
        };
        let state = if shard.spec.paused {
            "paused"
        } else {
            "active"
        };
        if !optional_filter_matches(&query.phase, &phase)
            || !optional_filter_matches(&query.state, state)
        {
            continue;
        }
        let haystack = format!(
            "{} {} {:?} {} {} {}",
            shard.name,
            shard.spec.cell,
            shard.spec.class,
            shard.spec.environment,
            shard.spec.image,
            symbols.join(" ")
        );
        if !matches_tokens(&tokens, &haystack) {
            continue;
        }
        let totals = per_pod_totals(shard, &deployments);
        count_group(&mut groups, "phase", &phase);
        count_group(&mut groups, "state", state);
        items.push(json!({
            "name": shard.name,
            "namespace": shard.namespace,
            "cell": shard.spec.cell,
            "class": shard.spec.class,
            "environment": shard.spec.environment,
            "replicas": shard.spec.replicas,
            "image": shard.spec.image,
            "paused": shard.spec.paused,
            "processes": totals.processes,
            "disabledProcesses": all_deployments.len() - deployments.len(),
            "slots": shard.spec.packing.max_processes_per_pod,
            "freeSlots": shard
                .spec
                .packing
                .max_processes_per_pod
                .saturating_sub(all_deployments.len() as u16),
            "symbols": symbols,
            "perPod": {
                "cpuRequestMillis": totals.cpu_request_millis,
                "cpuRequest": format_cpu(totals.cpu_request_millis),
                "memoryRequestBytes": totals.memory_request_bytes,
                "memoryRequest": format_bytes(totals.memory_request_bytes),
            },
            "phase": shard.status.phase,
        }));
    }
    let mut page = paged_list(items, &query, groups);
    page["validation"] = json!(report);
    Json(page)
}

async fn create_shard(
    State(store): State<Arc<Store>>,
    Json(shard): Json<SymbolShard>,
) -> Result<Json<Value>, ApiError> {
    let mut created = None;
    store
        .mutate(|catalog| {
            created = Some(provision::create_empty_shard(catalog, shard)?);
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "shard": created })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DropShardRequest {
    /// Keep the PVCs so the shard can be recreated from its data. Defaults to the safe choice.
    #[serde(default = "default_retain_storage")]
    retain_storage: bool,
}

fn default_retain_storage() -> bool {
    true
}

async fn drop_shard(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(request): Json<DropShardRequest>,
) -> Result<Json<Value>, ApiError> {
    let mut drop = None;
    store
        .mutate(|catalog| {
            drop = Some(provision::drop_shard(
                catalog,
                &name,
                request.retain_storage,
            )?);
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "drop": drop })))
}

async fn pause_shard(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    set_shard_paused(store, name, true).await
}

async fn resume_shard(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    set_shard_paused(store, name, false).await
}

async fn set_shard_paused(
    store: Arc<Store>,
    name: String,
    paused: bool,
) -> Result<Json<Value>, ApiError> {
    let action = if paused {
        "pause-shard"
    } else {
        "resume-shard"
    };
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let shard = catalog.shards.get(&name).cloned().ok_or_else(|| {
                ApiError::not_found("shard_not_found", format!("unknown shard {name}"))
            })?;
            if shard.spec.paused == paused {
                catalog.audit(
                    "api",
                    action,
                    &name,
                    format!(
                        "unchanged; shard {name} is already {}",
                        if paused { "paused" } else { "running" }
                    ),
                );
                result = json!({
                    "shard": name,
                    "paused": paused,
                    "changed": false,
                    "notes": [if paused {
                        "the shard is already paused"
                    } else {
                        "the shard is already running"
                    }],
                });
                return Ok(());
            }
            if let Some(target) = catalog.shards.get_mut(&name) {
                target.spec.paused = paused;
                target.status.phase = crate::model::Phase::Pending;
                target.status.conditions.clear();
            }
            let report = validate_catalog(catalog);
            let scope = shard_validation_scope(catalog, &name);
            let scoped = report.scoped(&scope);
            if !scoped.is_ok() {
                return Err(ApiError::unprocessable(scoped));
            }
            catalog.audit(
                "api",
                action,
                &name,
                format!(
                    "{} shard {name} ({} replicas, image {})",
                    if paused { "paused" } else { "resumed" },
                    shard.spec.replicas,
                    shard.spec.image
                ),
            );
            result = json!({
                "shard": name,
                "paused": paused,
                "changed": true,
                "replicas": shard.spec.replicas,
                "image": shard.spec.image,
                "notes": [if paused {
                    "the operator stops membership and image mutations; running pods are unchanged until their symbols are shut down or the shard is resized"
                } else {
                    "the operator resumes reconciliation and rollout checks; wait for SymbolShard.status.phase=Ready"
                }],
            });
            Ok(())
        })
        .await?;
    Ok(Json(result))
}

async fn create_symbol(
    State(store): State<Arc<Store>>,
    Json(request): Json<CreateSymbolRequest>,
) -> Result<Json<Value>, ApiError> {
    let mut placement = None;
    store
        .mutate(|catalog| {
            placement = Some(provision::place_symbol(catalog, request)?);
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "placement": placement })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateSymbolMarketHoursRequest {
    /// Calendar to set; `null` clears the symbol's market-hours gate.
    #[serde(default)]
    market_hours: Option<MarketHoursSpec>,
}

/// Set or clear the optional exchange calendar on a TradingSymbol. The
/// calendar is rendered into order-system target configs but excluded from the
/// engine config hash, so calendar edits do not call `ConfigureSymbol`.
async fn update_symbol_market_hours(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(request): Json<UpdateSymbolMarketHoursRequest>,
) -> Result<Json<Value>, ApiError> {
    let mut updated = None;
    store
        .mutate(|catalog| {
            let mut symbol = catalog.symbols.get(&name).cloned().ok_or_else(|| {
                ApiError::not_found("symbol_not_found", format!("unknown symbol {name}"))
            })?;
            symbol.spec.market_hours = request.market_hours.clone();
            catalog.symbols.insert(name.clone(), symbol.clone());
            let report = validate_catalog(catalog);
            if !report.is_ok() {
                return Err(ApiError::unprocessable(report));
            }
            catalog.audit(
                "api",
                "update-symbol-market-hours",
                &name,
                if symbol.spec.market_hours.is_some() {
                    "updated marketHours calendar"
                } else {
                    "cleared marketHours calendar"
                },
            );
            updated = Some(symbol);
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "symbol": updated })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpgradeShardRequest {
    image: String,
    release: Release,
}

async fn upgrade_shard(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(request): Json<UpgradeShardRequest>,
) -> Result<Json<Value>, ApiError> {
    let mut upgrade = None;
    store
        .mutate(|catalog| {
            upgrade = Some(provision::upgrade_shard(
                catalog,
                &name,
                request.image,
                request.release,
            )?);
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "upgrade": upgrade })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpgradeMarketDataRequest {
    image: String,
    /// Omit to keep the service's current release while changing only the image.
    #[serde(default)]
    release: Option<Release>,
}

async fn upgrade_market_data(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(request): Json<UpgradeMarketDataRequest>,
) -> Result<Json<Value>, ApiError> {
    let mut upgrade = None;
    store
        .mutate(|catalog| {
            let release = request
                .release
                .clone()
                .or_else(|| {
                    catalog
                        .market_data_services
                        .get(&name)
                        .map(|service| service.spec.release.clone())
                })
                .ok_or_else(|| {
                    ApiError::not_found(
                        "market_data_not_found",
                        format!("unknown market-data service {name}"),
                    )
                })?;
            upgrade = Some(provision::upgrade_market_data_service(
                catalog,
                &name,
                request.image.clone(),
                release,
            )?);
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "upgrade": upgrade })))
}

#[derive(Debug, Deserialize)]
struct EditMarketDataServiceRequest {
    spec: MarketDataServiceSpec,
}

/// Edit the desired spec of a market-data service. Image and release are owned by the
/// upgrade/rollback endpoints and are silently preserved, so a GUI can submit the whole spec it
/// loaded without accidentally scheduling a rollout.
async fn edit_market_data_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(request): Json<EditMarketDataServiceRequest>,
) -> Result<Json<Value>, ApiError> {
    let mut updated = None;
    store
        .mutate(|catalog| {
            let existing = catalog.market_data_services.get(&name).cloned().ok_or_else(|| {
                ApiError::not_found(
                    "market_data_not_found",
                    format!("unknown market-data service {name}"),
                )
            })?;
            let mut spec = request.spec;
            if spec.replicas == 0 {
                return Err(ApiError::bad_request(
                    "invalid_replicas",
                    "spec.replicas must be greater than zero",
                ));
            }
            let image = existing.spec.image.clone();
            let release = existing.spec.release.clone();
            spec.image = image.clone();
            spec.release = release.clone();
            let service = MarketDataService {
                name: existing.name.clone(),
                namespace: existing.namespace.clone(),
                spec,
                status: existing.status,
            };
            catalog.market_data_services.insert(name.clone(), service.clone());
            let mut scope = BTreeSet::new();
            scope.insert(name.clone());
            let report = validate_catalog(catalog).scoped(&scope);
            if !report.is_ok() {
                return Err(ApiError::unprocessable(report));
            }
            catalog.audit(
                "api",
                "edit-market-data",
                &name,
                format!(
                    "updated market-data spec; kept image {image} and release wire v{} snapshot v{}",
                    release.wire_version, release.snapshot_version
                ),
            );
            updated = Some(service);
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "marketDataService": updated })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScaleMarketDataRequest {
    replicas: u32,
    #[serde(default)]
    min_replicas: Option<u32>,
    #[serde(default)]
    max_replicas: Option<u32>,
}

fn bounded_u16(value: u32, field: &str) -> Result<u16, ApiError> {
    u16::try_from(value).map_err(|_| {
        ApiError::bad_request(
            field,
            format!(
                "{field} must be between 0 and {} for a Deployment",
                u16::MAX
            ),
        )
    })
}

async fn scale_market_data(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(request): Json<ScaleMarketDataRequest>,
) -> Result<Json<Value>, ApiError> {
    let mut updated = None;
    store
        .mutate(|catalog| {
            let service = catalog.market_data_services.get(&name).cloned().ok_or_else(|| {
                ApiError::not_found(
                    "market_data_not_found",
                    format!("unknown market-data service {name}"),
                )
            })?;
            let replicas = bounded_u16(request.replicas, "replicas")?;
            if replicas == 0 && !service.spec.paused {
                return Err(ApiError::bad_request(
                    "invalid_replicas",
                    "replicas must be greater than zero; pause the service to scale to zero",
                ));
            }
            let min_replicas = match request.min_replicas {
                Some(value) => {
                    let min = bounded_u16(value, "min_replicas")?;
                    if min == 0 {
                        return Err(ApiError::bad_request(
                            "invalid_min_replicas",
                            "min_replicas must be greater than zero",
                        ));
                    }
                    min
                }
                None => service.spec.autoscaling.min_replicas,
            };
            let max_replicas = match request.max_replicas {
                Some(value) => bounded_u16(value, "max_replicas")?,
                None => service.spec.autoscaling.max_replicas,
            };
            if max_replicas > 0 && (min_replicas > replicas || replicas > max_replicas) {
                return Err(ApiError::bad_request(
                    "invalid_replica_bounds",
                    format!(
                        "replicas {replicas} must be between minReplicas {min_replicas} and maxReplicas {max_replicas}"
                    ),
                ));
            }
            let target = catalog.market_data_services.get_mut(&name).ok_or_else(|| {
                ApiError::not_found(
                    "market_data_not_found",
                    format!("unknown market-data service {name}"),
                )
            })?;
            target.spec.replicas = replicas;
            target.spec.autoscaling.min_replicas = min_replicas;
            target.spec.autoscaling.max_replicas = max_replicas;
            let scaled = target.clone();
            let mut scope = BTreeSet::new();
            scope.insert(name.clone());
            let report = validate_catalog(catalog).scoped(&scope);
            if !report.is_ok() {
                return Err(ApiError::unprocessable(report));
            }
            catalog.audit(
                "api",
                "scale-market-data",
                &name,
                format!(
                    "scaled {name} to {replicas} replicas (HPA {min_replicas}..{}); release and image unchanged",
                    if max_replicas == 0 {
                        "derived".to_string()
                    } else {
                        max_replicas.to_string()
                    }
                ),
            );
            updated = Some(scaled);
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "marketDataService": updated })))
}

/// Roll back a market-data service to the image/release saved by the last update. The response
/// uses the same `{ "upgrade": ... }` shape as `/upgrade` so callers can share one lifecycle UI.
async fn rollback_market_data(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let mut rollback = None;
    store
        .mutate(|catalog| {
            rollback = Some(provision::rollback_market_data_service(catalog, &name)?);
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "upgrade": rollback })))
}

/// Read-only plan for a market-data service.
///
/// Without `?scenario=` the plan is built from the live observation (Deployment/pods +
/// `/ready` + `/metrics` via the CRD backend, or the operator-written CR status in offline
/// stores). `?scenario=` explicitly selects the secondary synthetic simulator.
async fn market_data_plan(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Query(query): Query<ScenarioQuery>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let (observation, source, origin, scenario, warnings) = match query.scenario.as_deref() {
        Some(value) => {
            let scenario = MarketDataScenario::parse(value)?;
            let observation = crate::reconcile::simulate_market_data(&catalog, &name, scenario)?;
            (
                observation,
                "simulated",
                "simulated",
                Some(value.to_string()),
                Vec::new(),
            )
        }
        None => {
            let service = catalog.market_data_services.get(&name).ok_or_else(|| {
                ApiError::not_found(
                    "market_data_not_found",
                    format!("unknown market-data service {name}"),
                )
            })?;
            let live = store.live_market_data_observation(&catalog, service).await;
            (live.observation, "live", live.origin, None, live.warnings)
        }
    };
    let plan = crate::reconcile::plan_market_data(
        &catalog,
        &name,
        &observation,
        query.target_image.as_deref(),
        query.target_release().as_ref(),
    )?;
    Ok(plan_response(
        plan,
        &observation,
        source,
        origin,
        scenario.as_deref(),
        warnings,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MarketDataPlanRequest {
    /// Explicit observation; when absent the live observation (or `scenario`) is used.
    #[serde(default)]
    observation: Option<MarketDataObservation>,
    #[serde(default)]
    scenario: Option<String>,
    #[serde(default)]
    target_image: Option<String>,
    #[serde(default)]
    target_release: Option<Release>,
}

async fn post_market_data_plan(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(request): Json<MarketDataPlanRequest>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let (observation, source, origin, scenario, warnings) = match request.observation {
        Some(mut observation) => {
            if !observation.service.is_empty() && observation.service != name {
                return Err(ApiError::bad_request(
                    "observation_service",
                    format!(
                        "observation is for {} but the path is {name}",
                        observation.service
                    ),
                ));
            }
            if observation.service.is_empty() {
                observation.service = name.clone();
            }
            if observation.now == 0 {
                observation.now = now_epoch();
            }
            (observation, "explicit", "explicit", None, Vec::new())
        }
        None => match request.scenario.as_deref() {
            Some(value) => {
                let scenario = MarketDataScenario::parse(value)?;
                let observation =
                    crate::reconcile::simulate_market_data(&catalog, &name, scenario)?;
                (
                    observation,
                    "simulated",
                    "simulated",
                    Some(value.to_string()),
                    Vec::new(),
                )
            }
            None => {
                let service = catalog.market_data_services.get(&name).ok_or_else(|| {
                    ApiError::not_found(
                        "market_data_not_found",
                        format!("unknown market-data service {name}"),
                    )
                })?;
                let live = store.live_market_data_observation(&catalog, service).await;
                (live.observation, "live", live.origin, None, live.warnings)
            }
        },
    };
    let plan = crate::reconcile::plan_market_data(
        &catalog,
        &name,
        &observation,
        request.target_image.as_deref(),
        request.target_release.as_ref(),
    )?;
    Ok(plan_response(
        plan,
        &observation,
        source,
        origin,
        scenario.as_deref(),
        warnings,
    ))
}

/// Read-only change dry-run: evaluate a candidate change, render the affected manifests and
/// return CR + manifest diffs plus the live reconcile plan for shard/market-data targets. It
/// never mutates the catalog, applies Kubernetes objects or writes audit rows.
async fn dry_run(
    State(store): State<Arc<Store>>,
    Json(request): Json<DryRunRequest>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let outcome = crate::dryrun::evaluate(&catalog, &request)?;
    let mut live_plan = None;
    if crate::dryrun::is_live_plan_kind(outcome.kind)
        && request.live_plan.unwrap_or(true)
        && outcome.valid
    {
        match outcome.kind {
            crate::dryrun::TargetKind::Shard => {
                if let Some(shard) = catalog.shards.get(&outcome.name) {
                    let mut live = store.live_shard_observation(&catalog, shard).await;
                    apply_live_backup_status(&store, &outcome.name, &mut live.observation).await;
                    let target_image = outcome
                        .candidate
                        .shards
                        .get(&outcome.name)
                        .map(|target| target.spec.image.clone());
                    let target_release =
                        crate::dryrun::shard_release(&outcome.candidate, &outcome.name);
                    if let Ok(plan) = crate::reconcile::plan_shard(
                        &outcome.candidate,
                        &outcome.name,
                        &live.observation,
                        target_image.as_deref(),
                        target_release.as_ref(),
                    ) {
                        live_plan = Some(plan_response_value(
                            plan,
                            &live.observation,
                            "live",
                            live.origin,
                            None,
                            live.warnings,
                        ));
                    }
                }
            }
            crate::dryrun::TargetKind::MarketData => {
                if let Some(service) = catalog.market_data_services.get(&outcome.name) {
                    let live = store.live_market_data_observation(&catalog, service).await;
                    let target_image = outcome
                        .candidate
                        .market_data_services
                        .get(&outcome.name)
                        .map(|target| target.spec.image.clone());
                    let target_release =
                        crate::dryrun::market_data_release(&outcome.candidate, &outcome.name);
                    if let Ok(plan) = crate::reconcile::plan_market_data(
                        &outcome.candidate,
                        &outcome.name,
                        &live.observation,
                        target_image.as_deref(),
                        target_release.as_ref(),
                    ) {
                        live_plan = Some(plan_response_value(
                            plan,
                            &live.observation,
                            "live",
                            live.origin,
                            None,
                            live.warnings,
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(Json(json!({
        "dryRun": true,
        "applied": false,
        "kind": outcome.kind.as_str(),
        "name": outcome.name,
        "action": outcome.action,
        "changed": outcome.changed,
        "valid": outcome.valid,
        "errors": outcome.errors,
        "validation": outcome.validation,
        "catalogDiff": outcome.catalog_diff,
        "beforeSpec": outcome.before_spec,
        "afterSpec": outcome.after_spec,
        "manifestDiff": outcome.manifest_diff,
        "renderedCount": outcome.rendered.len(),
        "rendered": outcome.rendered,
        "capacity": outcome.capacity,
        "targetImage": outcome.target_image,
        "targetRelease": outcome.target_release,
        "livePlan": live_plan,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MigrateRequest {
    target_shard: String,
    #[serde(default)]
    allow_restart: bool,
}

/// Body for `POST /api/v1/symbols/{name}/shutdown` and `/start`.
///
/// `allowRestart` is the explicit opt-in for a containers-mode shard that still hosts other
/// active engines. The default rejects the request because adding or removing a container
/// recreates every pod in the StatefulSet.
#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct LifecycleRequest {
    #[serde(default)]
    allow_restart: bool,
}

async fn shutdown_symbol(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(request): Json<LifecycleRequest>,
) -> Result<Json<Value>, ApiError> {
    let mut shutdown = None;
    store
        .mutate(|catalog| {
            shutdown = Some(provision::shutdown_symbol(
                catalog,
                &name,
                request.allow_restart,
            )?);
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "shutdown": shutdown })))
}

async fn start_symbol(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(request): Json<LifecycleRequest>,
) -> Result<Json<Value>, ApiError> {
    let mut start = None;
    store
        .mutate(|catalog| {
            start = Some(provision::start_symbol(
                catalog,
                &name,
                request.allow_restart,
            )?);
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "start": start })))
}

async fn migrate_symbol(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(request): Json<MigrateRequest>,
) -> Result<Json<Value>, ApiError> {
    let mut migration = None;
    store
        .mutate(|catalog| {
            migration = Some(provision::migrate_symbol(
                catalog,
                &name,
                &request.target_shard,
                request.allow_restart,
            )?);
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "migration": migration })))
}

#[derive(Debug, Deserialize)]
struct ScenarioQuery {
    #[serde(default)]
    scenario: Option<String>,
    #[serde(default)]
    target_image: Option<String>,
    #[serde(default)]
    wire_version: Option<u16>,
    #[serde(default)]
    snapshot_version: Option<u16>,
    #[serde(default)]
    mixed_version_safe: Option<bool>,
}

impl ScenarioQuery {
    fn target_release(&self) -> Option<Release> {
        if self.wire_version.is_none() && self.snapshot_version.is_none() {
            return None;
        }
        let default = Release::default();
        Some(Release {
            wire_version: self.wire_version.unwrap_or(default.wire_version),
            snapshot_version: self.snapshot_version.unwrap_or(default.snapshot_version),
            mixed_version_safe: self.mixed_version_safe.unwrap_or(false),
        })
    }
}

/// Direct URL of one engine process's operational console (`/console/`).
///
/// The link is not proxied by the manager: it assumes the operator's browser or bastion can
/// resolve the pod's headless-service DNS name. Inside the cluster that is always true; from a
/// workstation the URL needs a port-forward or an internal ingress.
fn engine_console_url(shard: &SymbolShard, pod: u8, http_port: u16) -> String {
    format!(
        "http://{name}-{pod}.{name}-headless.{namespace}.svc.cluster.local:{http_port}/console/",
        name = shard.workload_name(),
        namespace = shard_namespace(shard),
    )
}

type ConsoleClient = Client<HttpConnector, Full<Bytes>>;

fn console_client() -> &'static ConsoleClient {
    static CLIENT: OnceLock<ConsoleClient> = OnceLock::new();
    CLIENT.get_or_init(|| Client::builder(TokioExecutor::new()).build_http())
}

async fn console_index(
    State(store): State<Arc<Store>>,
    Extension(options): Extension<ConsoleOptions>,
    Path((name, symbol, pod)): Path<(String, String, u8)>,
    request: Request,
) -> Result<Response, ApiError> {
    proxy_console(&store, &options, &name, &symbol, pod, "", request).await
}

async fn console_proxy(
    State(store): State<Arc<Store>>,
    Extension(options): Extension<ConsoleOptions>,
    Path((name, symbol, pod, path)): Path<(String, String, u8, String)>,
    request: Request,
) -> Result<Response, ApiError> {
    proxy_console(&store, &options, &name, &symbol, pod, &path, request).await
}

/// Reverse-proxy one engine console so the browser only needs the manager origin.
///
/// This is deliberately narrow: only the console assets, its JSON APIs and the five guarded
/// console actions are forwardable. The engine's `/init`, `/write`, `/read` and Raft endpoints
/// are not reachable through this path.
async fn proxy_console(
    store: &Store,
    options: &ConsoleOptions,
    shard_name: &str,
    symbol: &str,
    pod: u8,
    path: &str,
    request: Request,
) -> Result<Response, ApiError> {
    let catalog = store.snapshot();
    let shard = catalog.shards.get(shard_name).ok_or_else(|| {
        ApiError::not_found("shard_not_found", format!("unknown shard {shard_name}"))
    })?;
    if pod >= shard.spec.replicas {
        return Err(ApiError::bad_request(
            "pod_out_of_range",
            format!("pod {pod} is outside 0..{}", shard.spec.replicas),
        ));
    }
    let deployment = catalog
        .shard_deployments(shard_name)
        .into_iter()
        .find(|deployment| deployment.spec.symbol_ref == symbol)
        .ok_or_else(|| {
            ApiError::not_found(
                "process_not_found",
                format!("shard {shard_name} does not host symbol {symbol}"),
            )
        })?;
    if deployment.spec.desired_state == DeploymentState::Disabled {
        return Err(ApiError::conflict(
            "process_disabled",
            format!("symbol {symbol} is shut down; no engine console is available"),
        ));
    }
    let upstream_path = console_upstream_path(path)?;
    let host = options.host.clone().unwrap_or_else(|| {
        let workload = shard.workload_name();
        format!(
            "{workload}-{pod}.{workload}-headless.{}.svc.cluster.local",
            shard.namespace
        )
    });
    let port = deployment.spec.placement.http_port;
    let query = request
        .uri()
        .query()
        .map(|query| format!("?{query}"))
        .unwrap_or_default();
    let url = format!("http://{host}:{port}{upstream_path}{query}");
    let uri: axum::http::Uri = url
        .parse()
        .map_err(|error| ApiError::internal(format!("engine console URL {url}: {error}")))?;

    let (parts, body) = request.into_parts();
    let request_method = parts.method.clone();
    // This route handles a raw Request, so axum's DefaultBodyLimit does not apply.
    // Cap the buffered body explicitly before forwarding it to the engine.
    const MAX_PROXY_BODY_BYTES: usize = 1024 * 1024;
    let body = axum::body::to_bytes(body, MAX_PROXY_BODY_BYTES)
        .await
        .map_err(|error| ApiError::bad_request("body", format!("read request body: {error}")))?;
    let request_body = body.clone();
    let mut upstream = axum::http::Request::builder().method(parts.method).uri(uri);
    for (name, value) in &parts.headers {
        if name.as_str() == "host"
            || name.as_str() == "content-length"
            || name.as_str() == "accept-encoding"
            || is_hop_by_hop(name)
        {
            continue;
        }
        upstream = upstream.header(name.clone(), value.clone());
    }
    let upstream = upstream
        .body(Full::new(body))
        .map_err(|error| ApiError::internal(format!("build console request: {error}")))?;
    let response = console_client().request(upstream).await.map_err(|error| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "engine_console_unreachable",
            format!("cannot reach the engine console at http://{host}:{port}: {error}"),
        )
    })?;
    let status = response.status();
    let headers = response.headers().clone();
    let body = response
        .into_body()
        .collect()
        .await
        .map_err(|error| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "engine_console_body",
                format!("read console response: {error}"),
            )
        })?
        .to_bytes();
    if is_mutating_method(&request_method) {
        let action = console_action_slug("console-engine", path);
        let target = format!("{shard_name}/{symbol}/pod-{pod}");
        let detail = format!(
            "engine console {request_method} /console/{path} returned {} on {shard_name}/{symbol} pod {pod}",
            status.as_u16()
        );
        let audit_path = format!("/console/{path}");
        record_console_action(
            store,
            ConsoleActionAudit {
                action: &action,
                target: &target,
                detail,
                method: &request_method,
                path: &audit_path,
                request_body: &request_body,
                status,
                response_body: &body,
            },
        )
        .await?;
    }
    let base = format!("/api/v1/shards/{shard_name}/processes/{symbol}/pods/{pod}/console");
    let body = if should_rewrite(&headers) {
        rewrite_console_body(&body, &base)
    } else {
        body.to_vec()
    };
    let mut out = Response::new(Body::from(body));
    *out.status_mut() = status;
    for (name, value) in &headers {
        if matches!(
            name.as_str(),
            "content-length" | "transfer-encoding" | "connection" | "content-encoding"
        ) {
            continue;
        }
        out.headers_mut().insert(name.clone(), value.clone());
    }
    Ok(out)
}

fn is_hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn should_rewrite(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value.starts_with("text/html")
                || value.starts_with("application/javascript")
                || value.starts_with("text/javascript")
        })
}

/// Rewrite the console's asset/API paths onto the manager proxy prefix.
///
/// Handles double-quoted, single-quoted and template-literal URLs (including
/// template expressions), absolute `/console/…`, `/health` and `/events`
/// paths, and console-relative `api/…` or `./api/…` fetch targets.
fn rewrite_console_body(body: &[u8], base: &str) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(body) else {
        return body.to_vec();
    };
    let mut out = text.to_string();
    for quote in ['"', '\'', '`'] {
        let replacements = [
            (format!("{quote}/console/"), format!("{quote}{base}/")),
            (
                format!("{quote}/health{quote}"),
                format!("{quote}{base}/health{quote}"),
            ),
            (
                format!("{quote}/events{quote}"),
                format!("{quote}{base}/events{quote}"),
            ),
            // Relative fetches resolve against the upstream console root when
            // served directly; anchor them to the manager proxy prefix so they
            // also work under `/console` without a trailing slash.
            (format!("{quote}./api/"), format!("{quote}{base}/api/")),
            (format!("{quote}api/"), format!("{quote}{base}/api/")),
        ];
        for (from, to) in replacements {
            out = out.replace(&from, &to);
        }
    }
    out.into_bytes()
}

/// Map a proxy subpath onto the engine console and reject everything else.
fn console_upstream_path(path: &str) -> Result<String, ApiError> {
    if path.is_empty() {
        return Ok("/console/".to_string());
    }
    if path == "health" {
        return Ok("/health".to_string());
    }
    if path == "events" {
        return Ok("/events".to_string());
    }
    let lower = path.to_ascii_lowercase();
    if lower.contains("..") || lower.contains("%2e") || lower.contains('\\') {
        return Err(ApiError::bad_request(
            "console_path",
            "engine console paths may not contain dot segments",
        ));
    }
    let allowed = matches!(
        path,
        "app.css" | "app.js" | "api/node" | "api/cluster" | "api/actions"
    ) || matches!(
        path,
        "api/actions/transfer-leader"
            | "api/actions/elect"
            | "api/actions/snapshot"
            | "api/actions/purge-log"
            | "api/actions/runtime-config"
    );
    if allowed {
        Ok(format!("/console/{path}"))
    } else {
        Err(ApiError::not_found(
            "console_path",
            format!("unknown engine console path {path}"),
        ))
    }
}

// ---------------------------------------------------------------------------
// Ledger consoles
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum LedgerConsoleKind {
    Spot,
    Perp,
    Delivery,
    Options,
}

impl LedgerConsoleKind {
    fn label(self) -> &'static str {
        match self {
            Self::Spot => "spot",
            Self::Perp => "perpetual",
            Self::Delivery => "delivery",
            Self::Options => "options",
        }
    }

    fn proxy_base(self, name: &str) -> String {
        let family = match self {
            Self::Spot => "ledger-services",
            Self::Perp => "perp-ledger-services",
            Self::Delivery => "delivery-ledger-services",
            Self::Options => "option-ledger-services",
        };
        format!("/api/v1/{family}/{name}/console")
    }

    fn missing(self, name: &str) -> ApiError {
        ApiError::not_found(
            "ledger_service_not_found",
            format!("unknown {} ledger service {name}", self.label()),
        )
    }
}

async fn ledger_console_index(
    State(store): State<Arc<Store>>,
    Extension(options): Extension<ConsoleOptions>,
    Path(name): Path<String>,
    request: Request,
) -> Result<Response, ApiError> {
    proxy_ledger_console(
        &store,
        &options,
        LedgerConsoleKind::Spot,
        &name,
        "",
        request,
    )
    .await
}

async fn ledger_console_proxy(
    State(store): State<Arc<Store>>,
    Extension(options): Extension<ConsoleOptions>,
    Path((name, path)): Path<(String, String)>,
    request: Request,
) -> Result<Response, ApiError> {
    proxy_ledger_console(
        &store,
        &options,
        LedgerConsoleKind::Spot,
        &name,
        &path,
        request,
    )
    .await
}

async fn perp_ledger_console_index(
    State(store): State<Arc<Store>>,
    Extension(options): Extension<ConsoleOptions>,
    Path(name): Path<String>,
    request: Request,
) -> Result<Response, ApiError> {
    proxy_ledger_console(
        &store,
        &options,
        LedgerConsoleKind::Perp,
        &name,
        "",
        request,
    )
    .await
}

async fn perp_ledger_console_proxy(
    State(store): State<Arc<Store>>,
    Extension(options): Extension<ConsoleOptions>,
    Path((name, path)): Path<(String, String)>,
    request: Request,
) -> Result<Response, ApiError> {
    proxy_ledger_console(
        &store,
        &options,
        LedgerConsoleKind::Perp,
        &name,
        &path,
        request,
    )
    .await
}

async fn delivery_ledger_console_index(
    State(store): State<Arc<Store>>,
    Extension(options): Extension<ConsoleOptions>,
    Path(name): Path<String>,
    request: Request,
) -> Result<Response, ApiError> {
    proxy_ledger_console(
        &store,
        &options,
        LedgerConsoleKind::Delivery,
        &name,
        "",
        request,
    )
    .await
}

async fn delivery_ledger_console_proxy(
    State(store): State<Arc<Store>>,
    Extension(options): Extension<ConsoleOptions>,
    Path((name, path)): Path<(String, String)>,
    request: Request,
) -> Result<Response, ApiError> {
    proxy_ledger_console(
        &store,
        &options,
        LedgerConsoleKind::Delivery,
        &name,
        &path,
        request,
    )
    .await
}

async fn option_ledger_console_index(
    State(store): State<Arc<Store>>,
    Extension(options): Extension<ConsoleOptions>,
    Path(name): Path<String>,
    request: Request,
) -> Result<Response, ApiError> {
    proxy_ledger_console(
        &store,
        &options,
        LedgerConsoleKind::Options,
        &name,
        "",
        request,
    )
    .await
}

async fn option_ledger_console_proxy(
    State(store): State<Arc<Store>>,
    Extension(options): Extension<ConsoleOptions>,
    Path((name, path)): Path<(String, String)>,
    request: Request,
) -> Result<Response, ApiError> {
    proxy_ledger_console(
        &store,
        &options,
        LedgerConsoleKind::Options,
        &name,
        &path,
        request,
    )
    .await
}

/// Reverse-proxy one ledger's embedded console through the manager origin.
///
/// The console Service pins the browser UI to voter 0; leader-only actions are
/// forwarded by the console itself. Only console assets, their JSON APIs and
/// the guarded action paths are reachable here.
async fn proxy_ledger_console(
    store: &Store,
    options: &ConsoleOptions,
    kind: LedgerConsoleKind,
    name: &str,
    path: &str,
    request: Request,
) -> Result<Response, ApiError> {
    let catalog = store.snapshot();
    let (namespace, api_port, paused) = match kind {
        LedgerConsoleKind::Spot => catalog.ledger_services.get(name).map(|service| {
            (
                service.namespace.clone(),
                service.spec.api_port,
                service.spec.paused,
            )
        }),
        LedgerConsoleKind::Perp => catalog.perp_ledger_services.get(name).map(|service| {
            (
                service.namespace.clone(),
                service.spec.api_port,
                service.spec.paused,
            )
        }),
        LedgerConsoleKind::Delivery => catalog.delivery_ledger_services.get(name).map(|service| {
            (
                service.namespace.clone(),
                service.spec.api_port,
                service.spec.paused,
            )
        }),
        LedgerConsoleKind::Options => catalog.option_ledger_services.get(name).map(|service| {
            (
                service.namespace.clone(),
                service.spec.api_port,
                service.spec.paused,
            )
        }),
    }
    .ok_or_else(|| kind.missing(name))?;
    if paused {
        return Err(ApiError::conflict(
            "ledger_paused",
            format!("{} ledger {name} is paused", kind.label()),
        ));
    }
    let upstream_path = ledger_console_upstream_path(path)?;
    let host = options.ledger_host.clone().unwrap_or_else(|| {
        format!(
            "{}-console.{}.svc.cluster.local",
            dns_label(name),
            if namespace.is_empty() {
                crate::crd::DEFAULT_NAMESPACE
            } else {
                &namespace
            }
        )
    });
    let port = options
        .ledger_port
        .unwrap_or_else(|| api_port.saturating_add(2));
    let query = request
        .uri()
        .query()
        .map(|query| format!("?{query}"))
        .unwrap_or_default();
    let url = format!("http://{host}:{port}{upstream_path}{query}");
    let uri: axum::http::Uri = url
        .parse()
        .map_err(|error| ApiError::internal(format!("ledger console URL {url}: {error}")))?;

    let (parts, body) = request.into_parts();
    let request_method = parts.method.clone();
    const MAX_PROXY_BODY_BYTES: usize = 1024 * 1024;
    let body = axum::body::to_bytes(body, MAX_PROXY_BODY_BYTES)
        .await
        .map_err(|error| ApiError::bad_request("body", format!("read request body: {error}")))?;
    let request_body = body.clone();
    let mut upstream = axum::http::Request::builder().method(parts.method).uri(uri);
    for (header_name, value) in &parts.headers {
        if header_name.as_str() == "host"
            || header_name.as_str() == "content-length"
            || header_name.as_str() == "accept-encoding"
            || is_hop_by_hop(header_name)
        {
            continue;
        }
        upstream = upstream.header(header_name.clone(), value.clone());
    }
    let upstream = upstream
        .body(Full::new(body))
        .map_err(|error| ApiError::internal(format!("build ledger console request: {error}")))?;
    let response = console_client().request(upstream).await.map_err(|error| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "ledger_console_unreachable",
            format!(
                "cannot reach the {} ledger console at http://{host}:{port}: {error}",
                kind.label()
            ),
        )
    })?;
    let status = response.status();
    let headers = response.headers().clone();
    let body = response
        .into_body()
        .collect()
        .await
        .map_err(|error| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "ledger_console_body",
                format!("read ledger console response: {error}"),
            )
        })?
        .to_bytes();
    if is_mutating_method(&request_method) {
        let prefix = format!("console-{}-ledger", kind.label());
        let action = console_action_slug(&prefix, path);
        let target = format!("{}-ledger/{name}", kind.label());
        let detail = format!(
            "{} ledger console {request_method} /console/{path} returned {} on {name}",
            kind.label(),
            status.as_u16()
        );
        let audit_path = format!("/console/{path}");
        record_console_action(
            store,
            ConsoleActionAudit {
                action: &action,
                target: &target,
                detail,
                method: &request_method,
                path: &audit_path,
                request_body: &request_body,
                status,
                response_body: &body,
            },
        )
        .await?;
    }
    let base = kind.proxy_base(name);
    let body = if should_rewrite(&headers) {
        rewrite_console_body(&body, &base)
    } else {
        body.to_vec()
    };
    let mut out = Response::new(Body::from(body));
    *out.status_mut() = status;
    for (header_name, value) in &headers {
        if matches!(
            header_name.as_str(),
            "content-length" | "transfer-encoding" | "connection" | "content-encoding"
        ) {
            continue;
        }
        out.headers_mut().insert(header_name.clone(), value.clone());
    }
    Ok(out)
}

/// Map a ledger console subpath onto the embedded UI and reject everything else.
fn ledger_console_upstream_path(path: &str) -> Result<String, ApiError> {
    if path.is_empty() {
        return Ok("/console/".to_string());
    }
    if path == "health" {
        return Ok("/health".to_string());
    }
    let lower = path.to_ascii_lowercase();
    if lower.contains("..") || lower.contains("%2e") || lower.contains('\\') {
        return Err(ApiError::bad_request(
            "ledger_console_path",
            "ledger console paths may not contain dot segments",
        ));
    }
    let allowed = matches!(
        path,
        // shared assets and the read-only lite consoles
        "app.css" | "app.js" | "api/summary" | "api/lookup"
        // spot ledger console reads
            | "api/node"
            | "api/cluster"
            | "api/ledger"
            | "api/ledger/order"
            | "api/actions"
        // spot ledger console guarded actions
            | "api/actions/transfer-leader"
            | "api/actions/snapshot"
            | "api/actions/purge-log"
            | "api/ledger/rebind"
            | "api/ledger/cancel-intent"
            | "api/ledger/target-status"
            | "api/ledger/prune-quarantined"
    );
    if allowed {
        Ok(format!("/console/{path}"))
    } else {
        Err(ApiError::not_found(
            "ledger_console_path",
            format!("unknown ledger console path {path}"),
        ))
    }
}

/// Use the real published backup timestamp when the CRD backend can read it.
///
/// Offline/demo backends keep the simulated observation so the GUI remains usable without a
/// cluster or a backup ConfigMap.
async fn apply_live_backup_status(store: &Store, shard: &str, observation: &mut ShardObservation) {
    if store.mode() != "crd" {
        return;
    }
    match store.backup_status(shard).await {
        Ok(Some(status)) => observation.last_backup_at = Some(status.report.bundle_created_at),
        Ok(None) => observation.last_backup_at = None,
        Err(_) => {}
    }
}

/// Leader information reported by CR status for one deployment.
#[derive(Debug, Clone, Default)]
struct LiveLeader {
    pod: Option<u8>,
    pod_name: Option<String>,
    addr: Option<String>,
    ready: bool,
    bootstrapped: bool,
}

fn shard_namespace(shard: &SymbolShard) -> &str {
    if shard.namespace.is_empty() {
        crate::crd::DEFAULT_NAMESPACE
    } else {
        shard.namespace.as_str()
    }
}

/// Parse the pod ordinal from a status `leaderPod` name (for example `quick-perp-2`).
fn pod_ordinal(value: &str, workload: &str, replicas: u8) -> Option<u8> {
    let value = value.trim();
    if value.is_empty() || replicas == 0 {
        return None;
    }
    let suffix = value
        .strip_prefix(workload)
        .and_then(|rest| rest.strip_prefix('-'))
        .or_else(|| value.rsplit_once('-').map(|(_, pod)| pod))
        .unwrap_or(value);
    let pod: u8 = suffix.parse().ok()?;
    (pod < replicas).then_some(pod)
}

/// Parse a pod ordinal from a status `leaderAddr` host (`<workload>-<pod>.<service>…:port`).
fn pod_ordinal_from_addr(value: &str, workload: &str, replicas: u8) -> Option<u8> {
    let host = value.split_whitespace().next()?;
    let host = host.rsplit('/').next().unwrap_or(host);
    let host = host.rsplit_once(':').map(|(host, _)| host).unwrap_or(host);
    let label = host.split('.').next().unwrap_or(host);
    pod_ordinal(label, workload, replicas)
}

fn route_for_deployment<'a>(
    catalog: &'a Catalog,
    deployment: &SymbolDeployment,
) -> Option<&'a SymbolRoute> {
    let matching = || {
        catalog
            .routes
            .values()
            .filter(|route| route.spec.symbol_ref == deployment.spec.symbol_ref)
    };
    matching()
        .find(|route| {
            route.spec.active_deployment_ref == deployment.name
                || route.status.active_deployment_ref == deployment.name
        })
        .or_else(|| matching().next())
}

/// Resolve the observed leader from `SymbolShard.status.symbols`,
/// `SymbolDeployment.status` and the active `SymbolRoute.status` (in that order).
fn deployment_leader(
    catalog: &Catalog,
    shard: &SymbolShard,
    deployment: &SymbolDeployment,
    symbol_status: Option<&ShardSymbolStatus>,
) -> LiveLeader {
    let workload = shard.workload_name();
    let replicas = shard.spec.replicas;
    let route = route_for_deployment(catalog, deployment);
    let name_candidates = [
        symbol_status.and_then(|status| status.leader_pod.as_deref()),
        deployment.status.leader_pod.as_deref(),
    ];
    let addr_candidates = [
        symbol_status.and_then(|status| status.leader_addr.as_deref()),
        deployment.status.leader_addr.as_deref(),
        route.and_then(|route| route.status.leader_addr.as_deref()),
    ];
    let mut pod = None;
    let mut pod_name = None;
    for candidate in name_candidates.into_iter().flatten() {
        if let Some(ordinal) = pod_ordinal(candidate, workload, replicas) {
            pod = Some(ordinal);
            pod_name = Some(candidate.trim().to_string());
            break;
        }
    }
    let mut addr = None;
    for candidate in addr_candidates.into_iter().flatten() {
        let candidate = candidate.trim();
        if !candidate.is_empty() {
            addr = Some(candidate.to_string());
            break;
        }
    }
    if pod.is_none() {
        for candidate in addr_candidates.into_iter().flatten() {
            if let Some(ordinal) = pod_ordinal_from_addr(candidate, workload, replicas) {
                pod = Some(ordinal);
                break;
            }
        }
    }
    if pod_name.is_none()
        && let Some(ordinal) = pod
    {
        pod_name = Some(format!("{workload}-{ordinal}"));
    }
    if addr.is_none()
        && let Some(ordinal) = pod
    {
        addr = Some(format!(
            "{workload}-{ordinal}.{workload}-headless.{}:{}",
            shard_namespace(shard),
            deployment.spec.placement.http_port
        ));
    }
    let ready = symbol_status
        .map(|status| status.ready)
        .unwrap_or(deployment.status.ready);
    let bootstrapped = pod.is_some() || addr.is_some();
    LiveLeader {
        pod,
        pod_name,
        addr,
        ready,
        bootstrapped,
    }
}

/// Build an observation from live CR status instead of synthesizing one.
fn live_shard_observation(catalog: &Catalog, shard: &SymbolShard) -> ShardObservation {
    let mut processes = Vec::new();
    for deployment in catalog.shard_deployments(&shard.name) {
        if deployment.spec.desired_state == DeploymentState::Disabled {
            continue;
        }
        let symbol_status = shard.status.symbols.iter().find(|status| {
            status.deployment_ref == deployment.name || status.name == deployment.spec.symbol_ref
        });
        let leader = deployment_leader(catalog, shard, deployment, symbol_status);
        let image = deployment
            .spec
            .image
            .clone()
            .filter(|image| !image.trim().is_empty())
            .unwrap_or_else(|| shard.spec.image.clone());
        for pod in 0..shard.spec.replicas {
            let is_leader = leader.pod == Some(pod);
            let node_ready = shard
                .status
                .nodes
                .iter()
                .find(|node| node.id == pod)
                .map(|node| node.ready);
            let ready = if is_leader {
                leader.ready
            } else {
                node_ready.unwrap_or(deployment.status.ready)
            };
            processes.push(ProcessObservation {
                symbol: deployment.spec.symbol_ref.clone(),
                deployment: deployment.name.clone(),
                pod,
                ready,
                leader: is_leader,
                bootstrapped: leader.bootstrapped,
                voters: Vec::new(),
                config_hash: symbol_status
                    .map(|status| status.config_hash.clone())
                    .unwrap_or_else(|| deployment.spec.config_hash.clone()),
                image: image.clone(),
                applied_index: symbol_status
                    .and_then(|status| status.applied_index)
                    .or(deployment.status.applied_index),
                release: None,
            });
        }
    }
    ShardObservation {
        shard: shard.name.clone(),
        processes,
        last_backup_at: None,
        now: now_epoch(),
    }
}

async fn shard_detail(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Query(query): Query<ScenarioQuery>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let shard = catalog
        .shards
        .get(&name)
        .ok_or_else(|| ApiError::not_found("shard_not_found", format!("unknown shard {name}")))?;
    // Simulation is opt-in (`?scenario=…`); the default detail view reports live CR status.
    let (mut observation, observation_source, scenario) = match query.scenario.as_deref() {
        Some(value) => {
            let scenario = Scenario::parse(value)?;
            (
                crate::reconcile::simulate(&catalog, &name, scenario),
                "simulated",
                Some(scenario),
            )
        }
        None => (Ok(live_shard_observation(&catalog, shard)), "live", None),
    };
    if observation_source == "live"
        && let Ok(observed) = observation.as_mut()
    {
        apply_live_backup_status(&store, &name, observed).await;
    }
    let validation = validate_catalog(&catalog);
    let all_deployments: Vec<&SymbolDeployment> = catalog.shard_deployments(&name);
    let deployments: Vec<&SymbolDeployment> = all_deployments
        .iter()
        .copied()
        .filter(|d| d.spec.desired_state != DeploymentState::Disabled)
        .collect();
    let symbols: Vec<&TradingSymbol> = deployments
        .iter()
        .filter_map(|d| catalog.symbols.get(&d.spec.symbol_ref))
        .collect();
    let routes: Vec<&SymbolRoute> = catalog
        .routes
        .values()
        .filter(|r| symbols.iter().any(|s| s.name == r.spec.symbol_ref))
        .collect();
    let cell = catalog.cells.get(&shard.spec.cell);
    let totals = per_pod_totals(shard, &deployments);
    let consoles: Vec<Value> = deployments
        .iter()
        .map(|deployment| {
            let symbol_status = shard.status.symbols.iter().find(|status| {
                status.deployment_ref == deployment.name
                    || status.name == deployment.spec.symbol_ref
            });
            let (pod, pod_name, leader, ready, leader_addr) = if observation_source == "simulated" {
                let row = observation.as_ref().ok().and_then(|observation| {
                    observation
                        .processes
                        .iter()
                        .find(|row| row.symbol == deployment.spec.symbol_ref && row.leader)
                });
                let pod = row.map(|row| row.pod).unwrap_or(0);
                let pod_name = format!("{}-{pod}", shard.workload_name());
                let leader_addr = row.map(|_| {
                    format!(
                        "{}-{pod}.{}-headless.{}:{}",
                        shard.workload_name(),
                        shard.workload_name(),
                        shard_namespace(shard),
                        deployment.spec.placement.http_port
                    )
                });
                (
                    pod,
                    pod_name,
                    row.is_some(),
                    row.is_some_and(|row| row.ready),
                    leader_addr,
                )
            } else {
                let target = deployment_leader(&catalog, shard, deployment, symbol_status);
                let pod = target.pod.unwrap_or(0);
                let pod_name = target
                    .pod_name
                    .unwrap_or_else(|| format!("{}-{pod}", shard.workload_name()));
                (
                    pod,
                    pod_name,
                    target.pod.is_some(),
                    target.ready,
                    target.addr,
                )
            };
            json!({
                "symbol": deployment.spec.symbol_ref,
                "deployment": deployment.name,
                "pod": pod,
                "podName": pod_name,
                "leader": leader,
                "ready": ready,
                "leaderAddr": leader_addr,
                "source": observation_source,
                "url": engine_console_url(shard, pod, deployment.spec.placement.http_port),
                "proxyUrl": format!(
                    "/api/v1/shards/{}/processes/{}/pods/{pod}/console/",
                    shard.name, deployment.spec.symbol_ref
                ),
            })
        })
        .collect();
    let mut scope: BTreeSet<String> = BTreeSet::from([shard.name.clone(), shard.spec.cell.clone()]);
    for deployment in &all_deployments {
        scope.insert(deployment.name.clone());
    }
    for symbol in catalog.symbols.values() {
        if all_deployments
            .iter()
            .any(|d| d.spec.symbol_ref == symbol.name)
        {
            scope.insert(symbol.name.clone());
        }
    }
    for route in &routes {
        scope.insert(route.name.clone());
    }
    let shard_validation = validation.scoped(&scope);
    Ok(Json(json!({
        "shard": shard,
        "cell": cell,
        "deployments": all_deployments,
        "symbols": symbols,
        "routes": routes,
        "observation": observation.ok(),
        "observationSource": observation_source,
        "scenario": scenario,
        "engineConsoles": consoles,
        "slots": shard.spec.packing.max_processes_per_pod,
        "freeSlots": shard
            .spec
            .packing
            .max_processes_per_pod
            .saturating_sub(all_deployments.len() as u16),
        "activeProcesses": deployments.len(),
        "disabledProcesses": all_deployments.len() - deployments.len(),
        "empty": deployments.is_empty(),
        "perPod": {
            "processes": totals.processes,
            "cpuRequestMillis": totals.cpu_request_millis,
            "cpuRequest": format_cpu(totals.cpu_request_millis),
            "memoryRequestBytes": totals.memory_request_bytes,
            "memoryRequest": format_bytes(totals.memory_request_bytes),
            "storageRequest": shard.spec.storage.size,
        },
        "resourceVersion": store.object_resource_version(CrdKind::Shard, &shard.namespace, &shard.name),
        "validation": validation,
        "shardValidation": shard_validation,
    })))
}

#[derive(Debug, Deserialize)]
struct RenderQuery {
    #[serde(default)]
    profile: Option<String>,
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    storage_class: Option<String>,
    #[serde(default)]
    replicas: Option<u8>,
    #[serde(default)]
    non_root: Option<bool>,
}

async fn manifests(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Query(query): Query<RenderQuery>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let options = render_options(query)?;
    let objects = render_shard(&catalog, &name, &options)?;
    let mut list = as_list(objects);
    list["metadata"] = json!({
        "name": format!("{name}-manifests"),
        "annotations": {
            "matching.io/profile": match options.profile {
                Profile::Local => "local",
                Profile::Production => "production",
            },
            "matching.io/rendered-by": "k8s_control_plane",
        },
    });
    Ok(Json(list))
}

fn render_options(query: RenderQuery) -> Result<RenderOptions, ApiError> {
    let profile = match query.profile.as_deref() {
        None | Some("production") | Some("prod") => Profile::Production,
        Some("local") => Profile::Local,
        Some(other) => {
            return Err(ApiError::bad_request(
                "profile",
                format!("unknown profile {other:?}; use production|local"),
            ));
        }
    };
    Ok(RenderOptions {
        profile,
        namespace: query.namespace,
        image_pull_policy: None,
        storage_class: query.storage_class,
        replicas: query.replicas,
        non_root: query.non_root,
    })
}

async fn shard_plan(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Query(query): Query<ScenarioQuery>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let (mut observation, source, origin, scenario, warnings) = match query.scenario.as_deref() {
        Some(value) => {
            let scenario = Scenario::parse(value)?;
            let observation = crate::reconcile::simulate(&catalog, &name, scenario)?;
            (
                observation,
                "simulated",
                "simulated",
                Some(value.to_string()),
                Vec::new(),
            )
        }
        None => {
            let shard = catalog.shards.get(&name).ok_or_else(|| {
                ApiError::not_found("shard_not_found", format!("unknown shard {name}"))
            })?;
            let live = store.live_shard_observation(&catalog, shard).await;
            (live.observation, "live", live.origin, None, live.warnings)
        }
    };
    if source == "live" {
        apply_live_backup_status(&store, &name, &mut observation).await;
    }
    let plan = crate::reconcile::plan_shard(
        &catalog,
        &name,
        &observation,
        query.target_image.as_deref(),
        query.target_release().as_ref(),
    )?;
    Ok(plan_response(
        plan,
        &observation,
        source,
        origin,
        scenario.as_deref(),
        warnings,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlanRequest {
    /// Explicit observation; when absent the live observation (or `scenario`) is used.
    #[serde(default)]
    observation: Option<ShardObservation>,
    #[serde(default)]
    scenario: Option<String>,
    #[serde(default)]
    target_image: Option<String>,
    /// Target release metadata drives rolling vs stop-the-world.
    #[serde(default)]
    target_release: Option<Release>,
}

async fn post_plan(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(request): Json<PlanRequest>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let (mut observation, source, origin, scenario, warnings) = match request.observation {
        Some(mut observation) => {
            if !observation.shard.is_empty() && observation.shard != name {
                return Err(ApiError::bad_request(
                    "observation_shard",
                    format!(
                        "observation is for {} but the path is {name}",
                        observation.shard
                    ),
                ));
            }
            if observation.shard.is_empty() {
                observation.shard = name.clone();
            }
            if observation.now == 0 {
                observation.now = crate::store::now_epoch();
            }
            (observation, "explicit", "explicit", None, Vec::new())
        }
        None => match request.scenario.as_deref() {
            Some(value) => {
                let scenario = Scenario::parse(value)?;
                let observation = crate::reconcile::simulate(&catalog, &name, scenario)?;
                (
                    observation,
                    "simulated",
                    "simulated",
                    Some(value.to_string()),
                    Vec::new(),
                )
            }
            None => {
                let shard = catalog.shards.get(&name).ok_or_else(|| {
                    ApiError::not_found("shard_not_found", format!("unknown shard {name}"))
                })?;
                let live = store.live_shard_observation(&catalog, shard).await;
                (live.observation, "live", live.origin, None, live.warnings)
            }
        },
    };
    if source == "live" {
        apply_live_backup_status(&store, &name, &mut observation).await;
    }
    let plan = crate::reconcile::plan_shard(
        &catalog,
        &name,
        &observation,
        request.target_image.as_deref(),
        request.target_release.as_ref(),
    )?;
    Ok(plan_response(
        plan,
        &observation,
        source,
        origin,
        scenario.as_deref(),
        warnings,
    ))
}

fn plan_response_value(
    plan: ReconcilePlan,
    observation: &(impl serde::Serialize + ?Sized),
    source: &str,
    origin: &str,
    scenario: Option<&str>,
    warnings: Vec<String>,
) -> Value {
    let observation_value = serde_json::to_value(observation).unwrap_or(Value::Null);
    let observed_at = observation_value.get("now").cloned().unwrap_or(Value::Null);
    json!({
        "plan": plan,
        "summary": summarize(&plan),
        "observation": observation_value,
        "observationSource": source,
        "observationOrigin": origin,
        "observationWarnings": warnings,
        "scenario": scenario,
        "observedAt": observed_at,
        "live": source == "live",
    })
}

fn plan_response(
    plan: ReconcilePlan,
    observation: &(impl serde::Serialize + ?Sized),
    source: &str,
    origin: &str,
    scenario: Option<&str>,
    warnings: Vec<String>,
) -> Json<Value> {
    Json(plan_response_value(
        plan,
        observation,
        source,
        origin,
        scenario,
        warnings,
    ))
}

fn simulation_allowed_in_store(mode: &str) -> Result<(), ApiError> {
    if mode == "crd" {
        return Err(ApiError::conflict(
            "simulate_live_mode",
            "Apply simulated status is disabled when the manager uses live CRDs; use the read-only preview plan instead",
        ));
    }
    Ok(())
}

async fn simulate(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Query(query): Query<ScenarioQuery>,
) -> Result<Json<Value>, ApiError> {
    simulation_allowed_in_store(store.mode())?;
    let scenario = query
        .scenario
        .as_deref()
        .map(Scenario::parse)
        .transpose()?
        .unwrap_or(Scenario::Ready);
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let observation = crate::reconcile::simulate(catalog, &name, scenario)?;
            crate::reconcile::apply_observed_routes(catalog, &observation);
            catalog.audit(
                "demo",
                "simulate",
                &name,
                format!("applied observed routes for scenario {:?}", scenario),
            );
            let symbols: Vec<String> = catalog
                .shard_deployments(&name)
                .iter()
                .map(|d| d.spec.symbol_ref.clone())
                .collect();
            result = json!({
                "scenario": scenario,
                "observation": observation,
                "routes": catalog.routes.values()
                    .filter(|r| symbols.contains(&r.spec.symbol_ref))
                    .collect::<Vec<_>>(),
                "audit": catalog.recent_audit(5),
            });
            Ok(())
        })
        .await?;
    Ok(Json(result))
}

async fn symbols(State(store): State<Arc<Store>>, Query(query): Query<ListQuery>) -> Json<Value> {
    let catalog = store.snapshot();
    let labels = catalog.symbol_labels();
    let option_symbols: BTreeSet<&str> = catalog
        .option_series
        .values()
        .map(|series| series.spec.symbol.as_str())
        .collect();
    let perp_symbols: BTreeSet<&str> = catalog
        .perp_ledger_services
        .values()
        .flat_map(|service| service.spec.markets.iter())
        .map(|market| market.symbol.as_str())
        .collect();
    let tokens = search_tokens(&query);
    let mut groups: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut items = Vec::new();
    for symbol in catalog.symbols.values() {
        let deployment = catalog
            .deployments
            .values()
            .find(|d| d.spec.symbol_ref == symbol.name);
        let shard = deployment.and_then(|d| catalog.shards.get(&d.spec.shard_ref));
        let route = catalog.route_for_symbol(&symbol.name);
        let family = if option_symbols.contains(symbol.name.as_str()) {
            "option"
        } else if perp_symbols.contains(symbol.name.as_str()) {
            "perp"
        } else {
            "spot"
        };
        let state = match deployment.map(|d| d.spec.desired_state) {
            Some(DeploymentState::Disabled) => "disabled",
            Some(DeploymentState::Active) => "active",
            Some(DeploymentState::Draining) => "draining",
            Some(DeploymentState::Shadow) => "shadow",
            None => "unassigned",
        };
        if !optional_filter_matches(&query.family, family)
            || !optional_filter_matches(&query.state, state)
        {
            continue;
        }
        let label = labels.get(&symbol.name).cloned().unwrap_or_default();
        let haystack = format!(
            "{} {} {} {} {} {} {}",
            symbol.name,
            label,
            family,
            state,
            shard.map(|s| s.name.as_str()).unwrap_or(""),
            shard
                .map(|s| format!("{:?}", s.spec.class))
                .unwrap_or_default(),
            route.map(|r| r.name.as_str()).unwrap_or(""),
        );
        if !matches_tokens(&tokens, &haystack) {
            continue;
        }
        let validation = validate_symbol(symbol);
        count_group(&mut groups, "family", family);
        count_group(&mut groups, "state", state);
        items.push(json!({
            "name": symbol.name,
            "label": label,
            "family": family,
            "state": state,
            "symbol": symbol,
            "deployment": deployment,
            "shard": shard.map(|s| s.name.clone()),
            "shardClass": shard.map(|s| s.spec.class),
            "route": route,
            "validation": validation,
        }));
    }
    Json(paged_list(items, &query, groups))
}

async fn deployments(State(store): State<Arc<Store>>) -> Json<Value> {
    let catalog = store.snapshot();
    Json(json!({
        "items": catalog.deployments.values().collect::<Vec<_>>(),
    }))
}

async fn routes(State(store): State<Arc<Store>>) -> Json<Value> {
    let catalog = store.snapshot();
    Json(json!({
        "items": catalog.routes.values().collect::<Vec<_>>(),
    }))
}

async fn market_data_services(
    State(store): State<Arc<Store>>,
    Query(query): Query<ListQuery>,
) -> Json<Value> {
    let catalog = store.snapshot();
    let tokens = search_tokens(&query);
    let mut groups: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut items = Vec::new();
    for service in catalog.market_data_services.values() {
        let phase = if service.spec.paused {
            "Paused".to_string()
        } else {
            format!("{:?}", service.status.phase)
        };
        let state = if service.spec.paused {
            "paused"
        } else {
            "active"
        };
        if !optional_filter_matches(&query.phase, &phase)
            || !optional_filter_matches(&query.state, state)
        {
            continue;
        }
        let sources = market_data_sources(&catalog, service);
        let haystack = format!(
            "{} {} {} {} {}",
            service.name,
            service.spec.cell,
            service.spec.image,
            service.spec.symbols.join(" "),
            sources
                .iter()
                .filter_map(|source| source["shard"].as_str())
                .collect::<Vec<_>>()
                .join(" ")
        );
        if !matches_tokens(&tokens, &haystack) {
            continue;
        }
        count_group(&mut groups, "phase", &phase);
        count_group(&mut groups, "state", state);
        let mut value = serde_json::to_value(service).unwrap_or(Value::Null);
        value["sources"] = Value::Array(sources);
        items.push(value);
    }
    Json(paged_list(items, &query, groups))
}

/// Engine shards that currently publish the symbols served by this fan-out tier.
fn market_data_sources(catalog: &Catalog, service: &MarketDataService) -> Vec<Value> {
    catalog
        .market_data_symbols(service)
        .into_iter()
        .map(|symbol| {
            let deployment = catalog
                .deployments
                .values()
                .find(|deployment| deployment.spec.symbol_ref == symbol);
            let shard =
                deployment.and_then(|deployment| catalog.shards.get(&deployment.spec.shard_ref));
            json!({
                "symbol": symbol,
                "deployment": deployment.map(|deployment| deployment.name.clone()),
                "shard": shard.map(|shard| shard.name.clone()),
                "namespace": deployment.map(|deployment| deployment.namespace.clone()),
            })
        })
        .collect()
}

async fn create_market_data_service(
    State(store): State<Arc<Store>>,
    Json(mut service): Json<MarketDataService>,
) -> Result<Json<Value>, ApiError> {
    service.name = service.name.trim().to_string();
    if service.name.is_empty() {
        return Err(ApiError::bad_request(
            "invalid_name",
            "market-data service name is required",
        ));
    }
    if service.spec.cell.trim().is_empty() {
        return Err(ApiError::bad_request(
            "cell_required",
            "spec.cell is required",
        ));
    }
    if service.spec.image.trim().is_empty() {
        return Err(ApiError::bad_request(
            "image_required",
            "spec.image is required",
        ));
    }
    if service.spec.replicas == 0 {
        return Err(ApiError::bad_request(
            "invalid_replicas",
            "spec.replicas must be greater than zero",
        ));
    }
    if service.spec.feed_groups.is_empty() && service.spec.symbols.is_empty() {
        return Err(ApiError::bad_request(
            "feed_group_required",
            "declare at least one feed group or symbol",
        ));
    }
    let mut group_names = BTreeSet::new();
    for group in &service.spec.feed_groups {
        if group.name.trim().is_empty() || !group_names.insert(group.name.clone()) {
            return Err(ApiError::bad_request(
                "invalid_feed_group",
                "feed group names must be non-empty and unique",
            ));
        }
    }
    let name = service.name.clone();
    store
        .mutate(|catalog| {
            if !catalog.cells.contains_key(&service.spec.cell) {
                return Err(ApiError::bad_request(
                    "unknown_cell",
                    format!("cell {} is not in the catalog", service.spec.cell),
                ));
            }
            let namespace = if !service.namespace.is_empty() {
                service.namespace.clone()
            } else {
                catalog
                    .cells
                    .get(&service.spec.cell)
                    .map(|cell| cell.namespace.clone())
                    .unwrap_or_default()
            };
            if catalog.market_data_services.contains_key(&name) {
                return Err(ApiError::bad_request(
                    "duplicate_name",
                    format!("market data service {name} already exists"),
                ));
            }
            service.namespace = namespace;
            catalog
                .market_data_services
                .insert(name.clone(), service.clone());
            // Run the same preflight as the GUI/validate endpoint so an invalid service
            // (unknown symbol, even multicast address, overlapping stream bases, release
            // mismatch) never reaches the CRD store.
            let mut candidate = catalog.clone();
            candidate
                .market_data_services
                .insert(name.clone(), service.clone());
            let report = validate_catalog(&candidate);
            let mut scope = BTreeSet::new();
            scope.insert(name.clone());
            let scoped = report.scoped(&scope);
            if !scoped.is_ok() {
                return Err(ApiError::unprocessable(scoped));
            }
            catalog.audit(
                "api",
                "create-market-data",
                &name,
                format!(
                    "created market-data service in cell {} ({} replicas, {} symbols)",
                    service.spec.cell,
                    service.spec.replicas,
                    service.spec.symbol_names().len()
                ),
            );
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "marketDataService": service })))
}

async fn market_data_service_detail(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let service = catalog.market_data_services.get(&name).ok_or_else(|| {
        ApiError::not_found("market_data_not_found", format!("unknown service {name}"))
    })?;
    let report = validate_catalog(&catalog);
    let mut scope = BTreeSet::new();
    scope.insert(name.clone());
    let (scheme, host) = if service.spec.websocket.ingress.is_empty() {
        (
            "ws",
            format!(
                "{}.{}.svc.cluster.local:{}",
                service.name, service.namespace, service.spec.websocket.port
            ),
        )
    } else {
        // The renderer only adds Ingress `spec.tls` when a Secret is configured;
        // a plaintext demo ingress must be advertised as ws://, not wss://.
        let scheme = if service.spec.websocket.tls_secret.trim().is_empty() {
            "ws"
        } else {
            "wss"
        };
        (
            scheme,
            service
                .spec
                .websocket
                .ingress
                .trim_end_matches('/')
                .to_string(),
        )
    };
    let fast_endpoint = format!("{scheme}://{host}/ws/<symbol>@<stream>");
    let terminal_endpoint =
        format!("{scheme}://{host}/stream?streams=<symbol>@<stream>/<symbol>@<stream>");
    let fast_only = service.spec.websocket.fast_only;
    Ok(Json(json!({
        "marketDataService": service,
        "resourceVersion": store.object_resource_version(CrdKind::MarketData, &service.namespace, &name),
        "sources": market_data_sources(&catalog, service),
        "endpoint": if fast_only {
            fast_endpoint.clone()
        } else {
            format!("{scheme}://{host}/ws")
        },
        "endpoints": {
            "fast": fast_endpoint,
            "terminal": if fast_only { Value::Null } else { json!(terminal_endpoint) },
        },
        "validation": report.scoped(&scope),
    })))
}

/// Live symbols reported by one market-data service.
///
/// The manager is in-cluster, so it can query the service's own `/ready` and
/// `/discovery/status` through the namespace DNS name. A service that is
/// unreachable is reported as `reachable: false` rather than failing the
/// endpoint, so the operator sees the stale condition instead of a blank view.
async fn market_data_live_symbols(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let service = catalog.market_data_services.get(&name).ok_or_else(|| {
        ApiError::not_found("market_data_not_found", format!("unknown service {name}"))
    })?;
    let namespace = crate::observe::market_data_namespace(&catalog, service);
    let base = crate::observe::market_data_base_url(&catalog, service);
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .map_err(|error| ApiError::internal(format!("build market-data client: {error}")))?;
    let discovery = fetch_service_json(&client, &format!("{base}/discovery/status")).await;
    let ready = fetch_service_json(&client, &format!("{base}/ready")).await;
    let metrics = fetch_service_json(&client, &format!("{base}/metrics")).await;
    let synthetic_names = market_data_synthetic_names(service);
    let mut response = live_symbols_body(
        discovery.as_ref().map_err(String::as_str),
        ready.as_ref().map_err(String::as_str),
        metrics.as_ref().map_err(String::as_str),
        &synthetic_names,
        now_epoch().saturating_mul(1_000),
    );
    if let Some(object) = response.as_object_mut() {
        object.insert("service".to_string(), json!(service.name));
        object.insert("namespace".to_string(), json!(namespace));
        object.insert("url".to_string(), json!(base));
    }
    Ok(Json(response))
}

/// Synthetic stream owners created by the service for derived options/market
/// streams; they must not inflate tradable-symbol denominators.
fn market_data_synthetic_names(service: &MarketDataService) -> BTreeSet<String> {
    let mut names = BTreeSet::from([
        "!index".to_string(),
        "!optionsymbol".to_string(),
        "!miniticker".to_string(),
        "!ticker".to_string(),
    ]);
    if let Some(options) = &service.spec.options_mark {
        let underlying = options.underlying.trim().to_ascii_lowercase();
        if !underlying.is_empty() {
            names.insert(underlying);
        }
    }
    names
}

fn metric_symbol<'a>(metrics: Option<&'a Value>, symbol: &str) -> Option<&'a Value> {
    metrics
        .and_then(|value| value.get("symbols"))
        .and_then(Value::as_object)
        .and_then(|symbols| symbols.get(symbol))
}

fn symbol_synthetic(
    symbol: &str,
    discovery_entry: Option<&Value>,
    ready_entry: Option<&Value>,
    metrics_entry: Option<&Value>,
    synthetic_names: &BTreeSet<String>,
) -> bool {
    let flagged = |entry: Option<&Value>| {
        entry
            .and_then(|value| value.get("synthetic"))
            .and_then(Value::as_bool)
            == Some(true)
    };
    flagged(discovery_entry)
        || flagged(ready_entry)
        || flagged(metrics_entry)
        || symbol.starts_with('!')
        || synthetic_names.contains(&symbol.to_ascii_lowercase())
}

fn live_field(ready_entry: Option<&Value>, metrics_entry: Option<&Value>, key: &str) -> Value {
    ready_entry
        .and_then(|entry| entry.get(key))
        .filter(|value| !value.is_null())
        .or_else(|| {
            metrics_entry
                .and_then(|entry| entry.get(key))
                .filter(|value| !value.is_null())
        })
        .cloned()
        .unwrap_or(Value::Null)
}

fn partial_error(source: &str, error: impl Into<String>) -> Value {
    json!({ "source": source, "error": error.into() })
}

fn history_error_message(history: &Value) -> String {
    let store_available = history
        .get("store_available")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let circuit_open = history
        .get("circuit_open")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !store_available {
        return if circuit_open {
            "history store unavailable (circuit open)".to_string()
        } else {
            "history store unavailable".to_string()
        };
    }
    let writer = history.get("writer");
    let count = |key: &str| {
        writer
            .and_then(|value| value.get(key))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    let mut parts = Vec::new();
    if count("blocked_windows") > 0 {
        parts.push(format!("{} blocked windows", count("blocked_windows")));
    }
    if count("input_incomplete_symbols") > 0 {
        parts.push(format!(
            "{} input-incomplete symbols",
            count("input_incomplete_symbols")
        ));
    }
    if writer
        .and_then(|value| value.get("seal_lag_exceeded"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        parts.push(format!(
            "seal lag {} ms",
            writer
                .and_then(|value| value.get("max_seal_lag_ms"))
                .and_then(Value::as_u64)
                .unwrap_or(0)
        ));
    }
    let dropped = history
        .get("dropped_events")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if dropped > 0 {
        parts.push(format!("{dropped} dropped events"));
    }
    if parts.is_empty() {
        "history writer is degraded".to_string()
    } else {
        format!("history writer is degraded ({})", parts.join(", "))
    }
}

fn live_quarantine_entries(
    discovery: Option<&Value>,
    ready: Option<&Value>,
    rows: &[Value],
    now_ms: u64,
) -> Vec<Value> {
    let mut entries: BTreeMap<String, Value> = BTreeMap::new();
    for source in [discovery, ready].into_iter().flatten() {
        let Some(records) = source.get("quarantined").and_then(Value::as_array) else {
            continue;
        };
        for record in records {
            let Some(symbol) = record.get("symbol").and_then(Value::as_str) else {
                continue;
            };
            let mut entry = record.clone();
            if let Some(object) = entry.as_object_mut() {
                object
                    .entry("state".to_string())
                    .or_insert_with(|| json!("quarantined"));
                if !object.contains_key("quarantine_reason")
                    && let Some(reason) = record.get("reason").cloned()
                {
                    object.insert("quarantine_reason".to_string(), reason);
                }
                if !object.contains_key("quarantine_attempts")
                    && let Some(attempts) = record.get("attempts").cloned()
                {
                    object.insert("quarantine_attempts".to_string(), attempts);
                }
                if !object.contains_key("quarantine_retryable")
                    && let Some(retryable) = record.get("retryable").cloned()
                {
                    object.insert("quarantine_retryable".to_string(), retryable);
                }
                let base = record
                    .get("first_seen_ms")
                    .and_then(Value::as_u64)
                    .or_else(|| record.get("ts_ms").and_then(Value::as_u64));
                if let Some(base) = base {
                    object.insert("age_ms".to_string(), json!(now_ms.saturating_sub(base)));
                }
            }
            entries.entry(symbol.to_string()).or_insert(entry);
        }
    }
    for row in rows {
        if row.get("quarantined").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let Some(symbol) = row.get("symbol").and_then(Value::as_str) else {
            continue;
        };
        entries.entry(symbol.to_string()).or_insert_with(|| {
            let reason = row.get("quarantine_reason").cloned().unwrap_or(Value::Null);
            let attempts = row
                .get("quarantine_attempts")
                .cloned()
                .unwrap_or(Value::Null);
            let retryable = row
                .get("quarantine_retryable")
                .cloned()
                .unwrap_or(Value::Null);
            json!({
                "symbol": symbol,
                "state": "quarantined",
                "reason": reason,
                "quarantine_reason": reason,
                "attempts": attempts,
                "quarantine_attempts": attempts,
                "retryable": retryable,
                "quarantine_retryable": retryable,
                "next_retry_ms": row.get("next_retry_ms").cloned().unwrap_or(Value::Null),
                "age_ms": row.get("age_ms").cloned().unwrap_or(Value::Null),
                "last_seen_ms": row.get("last_seen_ms").cloned().unwrap_or(Value::Null),
                "registration_id": row.get("registration_id").cloned().unwrap_or(Value::Null),
                "symbol_id": row.get("symbol_id").cloned().unwrap_or(Value::Null),
                "family": row.get("family").cloned().unwrap_or(Value::Null),
                "product": row.get("product").cloned().unwrap_or(Value::Null),
            })
        });
    }
    let mut values: Vec<Value> = entries.into_values().collect();
    values.sort_by(|left, right| {
        let age = |value: &Value| value.get("age_ms").and_then(Value::as_u64).unwrap_or(0);
        age(right).cmp(&age(left)).then_with(|| {
            left.get("symbol")
                .and_then(Value::as_str)
                .unwrap_or("")
                .cmp(right.get("symbol").and_then(Value::as_str).unwrap_or(""))
        })
    });
    values
}

fn live_discovery_counters(discovery: Option<&Value>, quarantined: usize) -> Value {
    let mut counters = discovery
        .and_then(|value| value.get("counters"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for key in [
        "registered_total",
        "heartbeat_total",
        "retired_total",
        "rejected_total",
        "stale_total",
        "parse_errors_total",
        "retry_attempts_total",
        "quarantine_recovered_total",
        "quarantined_count",
        "feed_quarantined_count",
        "live",
    ] {
        counters.entry(key.to_string()).or_insert_with(|| json!(0));
    }
    if let Some(discovery) = discovery {
        if let Some(value) = discovery.get("quarantined_count").cloned() {
            counters.insert("quarantined_count".to_string(), value);
        }
        if let Some(value) = discovery.get("feed_quarantined_count").cloned() {
            counters.insert("feed_quarantined_count".to_string(), value);
        }
        if let Some(value) = discovery.get("live").cloned() {
            counters.insert("live".to_string(), value);
        }
    } else {
        counters.insert("quarantined_count".to_string(), json!(quarantined));
    }
    Value::Object(counters)
}

fn live_symbols_body(
    discovery: Result<&Value, &str>,
    ready: Result<&Value, &str>,
    metrics: Result<&Value, &str>,
    synthetic_names: &BTreeSet<String>,
    now_ms: u64,
) -> Value {
    let discovery_ok = discovery.as_ref().ok().copied();
    let ready_ok = ready.as_ref().ok().copied();
    let metrics_ok = metrics.as_ref().ok().copied();
    let discovery_err = discovery.as_ref().err().copied();
    let ready_err = ready.as_ref().err().copied();
    let metrics_err = metrics.as_ref().err().copied();
    let mut symbols = merge_live_symbols(discovery_ok, ready_ok, metrics_ok, synthetic_names);
    // Record-only quarantine rows carry `last_seen_ms`; derive their age so
    // the UI can show how long the registration has been stuck.
    for row in &mut symbols {
        if row.get("age_ms").is_none_or(Value::is_null)
            && let Some(last_seen) = row.get("last_seen_ms").and_then(Value::as_u64)
            && let Some(object) = row.as_object_mut()
        {
            object.insert(
                "age_ms".to_string(),
                json!(now_ms.saturating_sub(last_seen)),
            );
        }
    }
    let mut partial_errors = Vec::new();
    if let Some(error) = discovery_err {
        partial_errors.push(partial_error("discovery", error));
    }
    if let Some(error) = ready_err {
        partial_errors.push(partial_error("ready", error));
    }
    if let Some(error) = metrics_err {
        partial_errors.push(partial_error("metrics", error));
    }
    if let Some(ready_value) = ready_ok {
        if ready_value.get("tasks_healthy").and_then(Value::as_bool) == Some(false) {
            let mut found = false;
            if let Some(tasks) = ready_value.get("tasks").and_then(Value::as_object) {
                for (name, task) in tasks {
                    if task.get("running").and_then(Value::as_bool) != Some(true) {
                        let error = task
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("task is not running");
                        partial_errors.push(partial_error("task", format!("{name}: {error}")));
                        found = true;
                    }
                }
            }
            if !found {
                partial_errors.push(partial_error(
                    "tasks",
                    "one or more critical tasks are not running",
                ));
            }
        }
        if let Some(history) = ready_value.get("history") {
            let history_ready = history
                .get("ready")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let degraded = history
                .get("degraded")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if degraded || !history_ready {
                partial_errors.push(partial_error("history", history_error_message(history)));
            }
        }
        if let Some(status) = ready_value.get("discovery")
            && status.get("enabled").and_then(Value::as_bool) == Some(true)
            && status.get("transport_ready").and_then(Value::as_bool) == Some(false)
        {
            partial_errors.push(partial_error(
                "discovery",
                "discovery transport is disconnected",
            ));
        }
    }
    if let Some(discovery_value) = discovery_ok
        && discovery_value.get("enabled").and_then(Value::as_bool) == Some(true)
        && discovery_value.get("connected").and_then(Value::as_bool) == Some(false)
        && !partial_errors.iter().any(|entry| {
            entry.get("source").and_then(Value::as_str) == Some("discovery")
                && entry
                    .get("error")
                    .and_then(Value::as_str)
                    .is_some_and(|message| message.contains("transport is disconnected"))
        })
    {
        partial_errors.push(partial_error(
            "discovery",
            "discovery transport is disconnected",
        ));
    }
    let reachable = discovery_ok.is_some() || ready_ok.is_some();
    let error = discovery_err
        .or(ready_err)
        .or(metrics_err)
        .map(Value::from)
        .unwrap_or(Value::Null);
    let total = symbols.len();
    let synthetic = symbols
        .iter()
        .filter(|row| row.get("synthetic").and_then(Value::as_bool) == Some(true))
        .count();
    let tradable = total.saturating_sub(synthetic);
    let tradable_ready = symbols
        .iter()
        .filter(|row| {
            row.get("synthetic").and_then(Value::as_bool) != Some(true)
                && row.get("ready").and_then(Value::as_bool) == Some(true)
        })
        .count();
    let history_ready = symbols
        .iter()
        .filter(|row| {
            row.get("synthetic").and_then(Value::as_bool) != Some(true)
                && row.get("history_ready").and_then(Value::as_bool) == Some(true)
        })
        .count();
    let quarantined_rows = symbols
        .iter()
        .filter(|row| row.get("quarantined").and_then(Value::as_bool) == Some(true))
        .count();
    let subscribers: u64 = symbols
        .iter()
        .filter_map(|row| row.get("subscribers").and_then(Value::as_u64))
        .sum();
    let quarantined = live_quarantine_entries(discovery_ok, ready_ok, &symbols, now_ms);
    let quarantined_count = quarantined.len();
    let counters = live_discovery_counters(discovery_ok, quarantined_count);
    json!({
        "reachable": reachable,
        "error": error,
        "partialErrors": partial_errors,
        "symbols": symbols,
        "summary": {
            "total": total,
            "tradable": tradable,
            "tradableReady": tradable_ready,
            "synthetic": synthetic,
            "quarantined": quarantined_rows,
            "historyReady": history_ready,
            "subscribers": subscribers,
        },
        "quarantined": quarantined,
        "quarantinedCount": quarantined_count,
        "counters": counters,
        "discovery": discovery_ok,
        "ready": ready_ok,
    })
}

async fn fetch_service_json(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| format!("{url}: {error}"))?;
    // `/ready` returns 503 with a useful body while a symbol is waiting; parse
    // any status code and let the caller decide how to present it.
    let body = response
        .text()
        .await
        .map_err(|error| format!("{url}: {error}"))?;
    serde_json::from_str(&body).map_err(|error| format!("{url}: invalid JSON: {error}"))
}

/// Combines the live discovery registry with the per-symbol readiness view
/// and the `/metrics` subscriber counts.
fn merge_live_symbols(
    discovery: Option<&Value>,
    ready: Option<&Value>,
    metrics: Option<&Value>,
    synthetic_names: &BTreeSet<String>,
) -> Vec<Value> {
    let mut rows: BTreeMap<String, Value> = BTreeMap::new();
    if let Some(symbols) = discovery
        .and_then(|value| value.get("symbols"))
        .and_then(Value::as_object)
    {
        for (symbol, entry) in symbols {
            let ready_entry = ready
                .and_then(|value| value.get("symbols"))
                .and_then(|symbols| symbols.get(symbol));
            let metrics_entry = metric_symbol(metrics, symbol);
            let synthetic = symbol_synthetic(
                symbol,
                Some(entry),
                ready_entry,
                metrics_entry,
                synthetic_names,
            );
            let discovery_ready = entry.get("ready").and_then(Value::as_bool).unwrap_or(false);
            let ready_ready = ready_entry
                .and_then(|value| value.get("ready"))
                .and_then(Value::as_bool);
            let discovery_quarantined = entry
                .get("quarantined")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || entry.get("state").and_then(Value::as_str) == Some("quarantined");
            let ready_quarantined = ready_entry.is_some_and(|value| {
                value
                    .get("quarantined")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || value.get("semantic_error").is_some_and(Value::is_string)
                    || value.get("state").and_then(Value::as_str) == Some("quarantined")
            });
            let quarantined = discovery_quarantined || ready_quarantined;
            // The two endpoints must agree: a symbol is ready only when both
            // discovery and the runtime report ready, and never while
            // quarantined. If /ready is unavailable, fall back to discovery.
            let ready = !quarantined && discovery_ready && ready_ready.unwrap_or(true);
            let state = if quarantined {
                json!("quarantined")
            } else {
                entry.get("state").cloned().unwrap_or(Value::Null)
            };
            let quarantine_reason = ready_entry
                .and_then(|value| value.get("quarantine_reason"))
                .filter(|value| !value.is_null())
                .or_else(|| {
                    entry
                        .get("quarantine_reason")
                        .filter(|value| !value.is_null())
                })
                .or_else(|| ready_entry.and_then(|value| value.get("semantic_error")))
                .cloned()
                .unwrap_or(Value::Null);
            rows.insert(
                symbol.clone(),
                json!({
                    "symbol": symbol,
                    "discovered": true,
                    "state": state,
                    "ready": ready,
                    "quarantined": quarantined,
                    "quarantine_reason": quarantine_reason,
                    "quarantine_attempts": entry
                        .get("quarantine_attempts")
                        .cloned()
                        .or_else(|| ready_entry.and_then(|value| value.get("quarantine_attempts")).cloned())
                        .unwrap_or(Value::Null),
                    "quarantine_retryable": entry
                        .get("quarantine_retryable")
                        .cloned()
                        .or_else(|| ready_entry.and_then(|value| value.get("quarantine_retryable")).cloned())
                        .unwrap_or(Value::Null),
                    "next_retry_ms": entry
                        .get("next_retry_ms")
                        .cloned()
                        .or_else(|| ready_entry.and_then(|value| value.get("next_retry_ms")).cloned())
                        .unwrap_or(Value::Null),
                    "synthetic": synthetic,
                    "tradable": !synthetic,
                    "history_ready": !quarantined
                        && entry
                            .get("history_ready")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    "registration_id": entry
                        .get("registration_id")
                        .cloned()
                        .unwrap_or(Value::Null),
                    "symbol_id": entry.get("symbol_id").cloned().unwrap_or(Value::Null),
                    "family": entry.get("family").cloned().unwrap_or(Value::Null),
                    "product": entry.get("product").cloned().unwrap_or(Value::Null),
                    "feed": entry.get("feed").cloned().unwrap_or(Value::Null),
                    "last_seen_ms": entry.get("last_seen_ms").cloned().unwrap_or(Value::Null),
                    "age_ms": entry.get("age_ms").cloned().unwrap_or(Value::Null),
                    "snapshot_seen": ready_entry
                        .and_then(|entry| entry.get("snapshot_seen"))
                        .cloned()
                        .unwrap_or(Value::Null),
                    "depth_stale": ready_entry
                        .and_then(|entry| entry.get("depth_stale"))
                        .cloned()
                        .unwrap_or(Value::Null),
                    "heartbeat_fresh": ready_entry
                        .and_then(|entry| entry.get("heartbeat_fresh"))
                        .cloned()
                        .unwrap_or(Value::Null),
                    "last_ts_ms": ready_entry
                        .and_then(|entry| entry.get("last_ts_ms"))
                        .cloned()
                        .unwrap_or(Value::Null),
                    "event_watermark_ms": ready_entry
                        .and_then(|entry| entry.get("event_watermark_ms"))
                        .cloned()
                        .unwrap_or(Value::Null),
                    "streams": live_field(ready_entry, metrics_entry, "streams"),
                    "subscribers": live_field(ready_entry, metrics_entry, "subscribers"),
                }),
            );
        }
    }
    // Static `--symbol` entries appear in `/ready` but not in the discovery
    // registry; include them so the table covers the whole live catalogue.
    // `/ready` also emits placeholders for discovered registrations that are
    // quarantined before a runtime exists.
    if let Some(symbols) = ready
        .and_then(|value| value.get("symbols"))
        .and_then(Value::as_object)
    {
        for (symbol, entry) in symbols {
            rows.entry(symbol.clone()).or_insert_with(|| {
                let discovery_entry = discovery
                    .and_then(|value| value.get("symbols"))
                    .and_then(Value::as_object)
                    .and_then(|symbols| symbols.get(symbol));
                let metrics_entry = metric_symbol(metrics, symbol);
                let synthetic = symbol_synthetic(
                    symbol,
                    discovery_entry,
                    Some(entry),
                    metrics_entry,
                    synthetic_names,
                );
                let quarantined = entry
                    .get("quarantined")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || entry.get("semantic_error").is_some_and(Value::is_string)
                    || entry.get("state").and_then(Value::as_str) == Some("quarantined");
                let quarantine_reason = entry
                    .get("quarantine_reason")
                    .filter(|value| !value.is_null())
                    .or_else(|| entry.get("semantic_error"))
                    .cloned()
                    .unwrap_or(Value::Null);
                json!({
                    "symbol": symbol,
                    "discovered": entry
                        .get("discovered")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    "synthetic": synthetic,
                    "tradable": !synthetic,
                    "state": if quarantined {
                        json!("quarantined")
                    } else {
                        entry.get("state").cloned().unwrap_or(Value::Null)
                    },
                    "ready": !quarantined
                        && entry.get("ready").and_then(Value::as_bool).unwrap_or(false),
                    "quarantined": quarantined,
                    "quarantine_reason": quarantine_reason,
                    "quarantine_attempts": entry
                        .get("quarantine_attempts")
                        .cloned()
                        .unwrap_or(Value::Null),
                    "quarantine_retryable": entry
                        .get("quarantine_retryable")
                        .cloned()
                        .unwrap_or(Value::Null),
                    "next_retry_ms": entry.get("next_retry_ms").cloned().unwrap_or(Value::Null),
                    "history_ready": if quarantined {
                        json!(false)
                    } else {
                        entry
                            .get("history_ready")
                            .cloned()
                            .unwrap_or(Value::Null)
                    },
                    "registration_id": entry
                        .get("registration_id")
                        .cloned()
                        .unwrap_or(Value::Null),
                    "symbol_id": entry.get("symbol_id").cloned().unwrap_or(Value::Null),
                    "family": entry.get("family").cloned().unwrap_or(Value::Null),
                    "product": entry.get("product").cloned().unwrap_or(Value::Null),
                    "feed": Value::Null,
                    "last_seen_ms": Value::Null,
                    "age_ms": Value::Null,
                    "snapshot_seen": entry.get("snapshot_seen").cloned().unwrap_or(Value::Null),
                    "depth_stale": entry.get("depth_stale").cloned().unwrap_or(Value::Null),
                    "heartbeat_fresh": entry.get("heartbeat_fresh").cloned().unwrap_or(Value::Null),
                    "last_ts_ms": entry.get("last_ts_ms").cloned().unwrap_or(Value::Null),
                    "event_watermark_ms": entry
                        .get("event_watermark_ms")
                        .cloned()
                        .unwrap_or(Value::Null),
                    "streams": live_field(Some(entry), metrics_entry, "streams"),
                    "subscribers": live_field(Some(entry), metrics_entry, "subscribers"),
                })
            });
        }
    }
    // Also include discovery quarantine records that failed before a runtime
    // was created, so the live-symbols table never hides a quarantined
    // registration that is absent from the discovery live map.
    for source in [discovery, ready].into_iter().flatten() {
        let Some(records) = source.get("quarantined").and_then(Value::as_array) else {
            continue;
        };
        for record in records {
            let Some(symbol) = record.get("symbol").and_then(Value::as_str) else {
                continue;
            };
            if rows.contains_key(symbol) {
                continue;
            }
            let metrics_entry = metric_symbol(metrics, symbol);
            let synthetic = symbol_synthetic(symbol, None, None, metrics_entry, synthetic_names);
            rows.insert(
                symbol.to_string(),
                json!({
                    "symbol": symbol,
                    "discovered": true,
                    "synthetic": synthetic,
                    "tradable": !synthetic,
                    "state": "quarantined",
                    "ready": false,
                    "quarantined": true,
                    "quarantine_reason": record.get("reason").cloned().unwrap_or(Value::Null),
                    "quarantine_attempts": record.get("attempts").cloned().unwrap_or(Value::Null),
                    "quarantine_retryable": record.get("retryable").cloned().unwrap_or(Value::Null),
                    "next_retry_ms": record.get("next_retry_ms").cloned().unwrap_or(Value::Null),
                    "history_ready": false,
                    "registration_id": record.get("registration_id").cloned().unwrap_or(Value::Null),
                    "symbol_id": record.get("symbol_id").cloned().unwrap_or(Value::Null),
                    "family": record.get("family").cloned().unwrap_or(Value::Null),
                    "product": record.get("product").cloned().unwrap_or(Value::Null),
                    "feed": Value::Null,
                    "last_seen_ms": record.get("ts_ms").cloned().unwrap_or(Value::Null),
                    "age_ms": Value::Null,
                    "snapshot_seen": false,
                    "depth_stale": true,
                    "heartbeat_fresh": false,
                    "last_ts_ms": Value::Null,
                    "event_watermark_ms": Value::Null,
                    "streams": live_field(None, metrics_entry, "streams"),
                    "subscribers": live_field(None, metrics_entry, "subscribers"),
                }),
            );
        }
    }
    rows.into_values().collect()
}

async fn market_data_manifests(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let objects = render_market_data_service(&catalog, &name, None)?;
    let mut list = as_list(objects);
    list["metadata"] = json!({
        "name": format!("{name}-manifests"),
        "annotations": {
            "matching.io/rendered-by": "k8s_control_plane",
        },
    });
    Ok(Json(list))
}

async fn order_systems(
    State(store): State<Arc<Store>>,
    Query(query): Query<ListQuery>,
) -> Json<Value> {
    let catalog = store.snapshot();
    let tokens = search_tokens(&query);
    let mut groups: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut items = Vec::new();
    for system in catalog.order_systems.values() {
        let phase = if system.spec.paused {
            "Paused".to_string()
        } else {
            format!("{:?}", system.status.phase)
        };
        let state = if system.spec.paused {
            "paused"
        } else {
            "active"
        };
        if !optional_filter_matches(&query.phase, &phase)
            || !optional_filter_matches(&query.state, state)
        {
            continue;
        }
        let mut item = serde_json::to_value(system).unwrap_or_else(|_| json!({}));
        match order_system_options_discovery_summary(&catalog, system) {
            Ok(options) => {
                item["resolvedOptions"] = Value::Array(options);
            }
            Err(error) => {
                item["resolvedOptions"] = json!([]);
                item["resolvedOptionsError"] = json!(error.message);
            }
        }
        match order_system_delivery_discovery_summary(&catalog, system) {
            Ok(delivery) => {
                item["resolvedDelivery"] = Value::Array(delivery);
            }
            Err(error) => {
                item["resolvedDelivery"] = json!([]);
                item["resolvedDeliveryError"] = json!(error.message);
            }
        }
        let target_symbols: Vec<&str> = system
            .spec
            .targets
            .iter()
            .map(|target| target.symbol.as_str())
            .collect();
        let haystack = format!(
            "{} {} {} {} {}",
            system.name,
            system.spec.cell,
            system.spec.image,
            system.spec.ingress,
            target_symbols.join(" ")
        );
        if !matches_tokens(&tokens, &haystack) {
            continue;
        }
        count_group(&mut groups, "phase", &phase);
        count_group(&mut groups, "state", state);
        items.push(item);
    }
    Json(paged_list(items, &query, groups))
}

async fn create_order_system(
    State(store): State<Arc<Store>>,
    Json(mut system): Json<OrderSystem>,
) -> Result<Json<Value>, ApiError> {
    system.name = system.name.trim().to_string();
    if system.name.is_empty() {
        return Err(ApiError::bad_request(
            "invalid_name",
            "order-system name is required",
        ));
    }
    if system.spec.cell.trim().is_empty() {
        return Err(ApiError::bad_request(
            "cell_required",
            "spec.cell is required",
        ));
    }
    if system.spec.image.trim().is_empty() {
        return Err(ApiError::bad_request(
            "image_required",
            "spec.image is required",
        ));
    }
    if system.spec.replicas == 0 {
        return Err(ApiError::bad_request(
            "invalid_replicas",
            "spec.replicas must be greater than zero",
        ));
    }
    if system.spec.shards.is_empty() {
        return Err(ApiError::bad_request(
            "shard_required",
            "declare at least one user-ID shard",
        ));
    }
    if system.spec.targets.is_empty() {
        return Err(ApiError::bad_request(
            "target_required",
            "declare at least one engine/symbol target",
        ));
    }
    let name = system.name.clone();
    store
        .mutate(|catalog| {
            if !catalog.cells.contains_key(&system.spec.cell) {
                return Err(ApiError::bad_request(
                    "unknown_cell",
                    format!("cell {} is not in the catalog", system.spec.cell),
                ));
            }
            if system.namespace.is_empty() {
                system.namespace = catalog
                    .cells
                    .get(&system.spec.cell)
                    .map(|cell| cell.namespace.clone())
                    .unwrap_or_default();
            }
            if catalog.order_systems.contains_key(&name) {
                return Err(ApiError::bad_request(
                    "duplicate_name",
                    format!("order system {name} already exists"),
                ));
            }
            catalog.order_systems.insert(name.clone(), system.clone());
            let report = validate_catalog(catalog);
            let mut scope = BTreeSet::new();
            scope.insert(name.clone());
            let scoped = report.scoped(&scope);
            if !scoped.is_ok() {
                return Err(ApiError::unprocessable(scoped));
            }
            catalog.audit(
                "api",
                "create-order-system",
                &name,
                format!(
                    "created order system in cell {} ({} replicas, {} targets)",
                    system.spec.cell,
                    system.spec.replicas,
                    system.spec.targets.len()
                ),
            );
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "orderSystem": system })))
}

async fn order_system_detail(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let system = catalog.order_systems.get(&name).ok_or_else(|| {
        ApiError::not_found(
            "order_system_not_found",
            format!("unknown order system {name}"),
        )
    })?;
    let report = validate_catalog(&catalog);
    let mut scope = BTreeSet::new();
    scope.insert(name.clone());
    let base = system.spec.ingress.trim().trim_end_matches('.');
    let service = dns_label(&system.name);
    let url = if base.is_empty() {
        format!(
            "http://{service}.{}.svc.cluster.local:{}",
            system.namespace, system.spec.port
        )
    } else {
        format!("http://{base}")
    };
    // Shard ranges are capacity metadata; every instance serves every user,
    // so all shard rows link to the same stateless order desk.
    let shards: Vec<Value> = system
        .spec
        .shards
        .iter()
        .map(|shard| {
            json!({
                "name": shard.name,
                "userIdMin": shard.user_id_min,
                "userIdMax": shard.user_id_max,
                "service": service,
                "url": url,
            })
        })
        .collect();
    let resolved_options = match order_system_options_discovery_summary(&catalog, system) {
        Ok(options) => json!({ "resolvedOptions": options }),
        Err(error) => json!({
            "resolvedOptions": [],
            "resolvedOptionsError": error.message,
        }),
    };
    let resolved_delivery = match order_system_delivery_discovery_summary(&catalog, system) {
        Ok(delivery) => json!({ "resolvedDelivery": delivery }),
        Err(error) => json!({
            "resolvedDelivery": [],
            "resolvedDeliveryError": error.message,
        }),
    };
    let mut body = json!({
        "orderSystem": system,
        "resourceVersion": store.object_resource_version(CrdKind::OrderSystem, &system.namespace, &name),
        "service": service,
        "url": url,
        "shards": shards,
        "validation": report.scoped(&scope),
    });
    if let Some(object) = body.as_object_mut()
        && let Some(options) = resolved_options.as_object()
    {
        for (key, value) in options {
            object.insert(key.clone(), value.clone());
        }
    }
    if let Some(object) = body.as_object_mut()
        && let Some(delivery) = resolved_delivery.as_object()
    {
        for (key, value) in delivery {
            object.insert(key.clone(), value.clone());
        }
    }
    Ok(Json(body))
}

async fn order_system_manifests(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let objects = render_order_system(&catalog, &name, None)?;
    let mut list = as_list(objects);
    list["metadata"] = json!({
        "name": format!("{name}-manifests"),
        "annotations": { "matching.io/rendered-by": "k8s_control_plane" },
    });
    Ok(Json(list))
}

async fn start_order_system(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    set_order_system_paused(store, name, false).await
}

async fn pause_order_system(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    set_order_system_paused(store, name, true).await
}

async fn set_order_system_paused(
    store: Arc<Store>,
    name: String,
    paused: bool,
) -> Result<Json<Value>, ApiError> {
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let mut system = catalog.order_systems.get(&name).cloned().ok_or_else(|| {
                ApiError::not_found(
                    "order_system_not_found",
                    format!("unknown order system {name}"),
                )
            })?;
            let action = if paused {
                "pause-order-system"
            } else {
                "start-order-system"
            };
            if system.spec.paused == paused {
                catalog.audit(
                    "api",
                    action,
                    &name,
                    format!("unchanged; order system is already {}", if paused { "paused" } else { "running" }),
                );
                result = json!({
                    "orderSystem": name,
                    "paused": paused,
                    "changed": false,
                    "notes": [if paused {
                        "the order system is already paused"
                    } else {
                        "the order system is already running"
                    }],
                });
                return Ok(());
            }
            system.spec.paused = paused;
            catalog.order_systems.insert(name.clone(), system.clone());
            let report = validate_catalog(catalog);
            let mut scope = BTreeSet::new();
            scope.insert(name.clone());
            let scoped = report.scoped(&scope);
            if !scoped.is_ok() {
                return Err(ApiError::unprocessable(scoped));
            }
            catalog.audit(
                "api",
                action,
                &name,
                format!(
                    "{} order system; replica floor {} image {}",
                    if paused { "paused" } else { "started" },
                    system.spec.replicas,
                    system.spec.image
                ),
            );
            result = json!({
                "orderSystem": name,
                "paused": paused,
                "changed": true,
                "replicas": system.spec.replicas,
                "image": system.spec.image,
                "notes": [if paused {
                    "the operator scales the stateless order shards to zero; socket traffic drains through preStop"
                } else {
                    "the operator restores the configured replica floor and HPA; wait for OrderSystem.status.phase=Ready"
                }],
            });
            Ok(())
        })
        .await?;
    Ok(Json(result))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpgradeOrderSystemRequest {
    image: String,
}

async fn upgrade_order_system(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(request): Json<UpgradeOrderSystemRequest>,
) -> Result<Json<Value>, ApiError> {
    let image = request.image.trim().to_string();
    if image.is_empty() {
        return Err(ApiError::bad_request(
            "image_required",
            "target image must not be empty",
        ));
    }
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let system = catalog.order_systems.get(&name).cloned().ok_or_else(|| {
                ApiError::not_found(
                    "order_system_not_found",
                    format!("unknown order system {name}"),
                )
            })?;
            if system.spec.paused {
                return Err(ApiError::conflict(
                    "order_system_paused",
                    format!("order system {name} is paused; resume it before changing the image"),
                ));
            }
            if system.spec.image == image {
                catalog.audit(
                    "api",
                    "upgrade-order-system",
                    &name,
                    format!("unchanged; order system {name} already has image {image}"),
                );
                result = json!({
                    "system": name,
                    "image": image,
                    "changed": false,
                    "shards": system.spec.shards.iter().map(|shard| shard.name.clone()).collect::<Vec<_>>(),
                    "steps": [],
                    "notes": ["the order system already has this image"],
                });
                return Ok(());
            }
            if let Some(target) = catalog.order_systems.get_mut(&name) {
                target.spec.image = image.clone();
                target.status.phase = crate::model::Phase::Pending;
                target.status.message =
                    "image update requested; operator rolling the order-system shards".to_string();
                target.status.conditions.clear();
            }
            let report = validate_catalog(catalog);
            let mut scope = BTreeSet::new();
            scope.insert(name.clone());
            let scoped = report.scoped(&scope);
            if !scoped.is_ok() {
                return Err(ApiError::unprocessable(scoped));
            }
            catalog.audit(
                "api",
                "upgrade-order-system",
                &name,
                format!("{image} on order system {name}; rolling user shards"),
            );
            result = json!({
                "system": name,
                "image": image,
                "changed": true,
                "shards": system.spec.shards.iter().map(|shard| shard.name.clone()).collect::<Vec<_>>(),
                "steps": [
                    { "action": "update-deployments", "detail": "operator writes the new image to every user-shard Deployment" },
                    { "action": "rolling-update", "detail": "each shard rolls with maxUnavailable: 0 and one surge pod; existing HTTP requests drain through termination" },
                    { "action": "verify", "detail": "operator reports per-shard ready replicas in OrderSystem.status" }
                ],
                "notes": ["order-system shards are stateless; no Raft quorum or leader transfer is involved"],
            });
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "upgrade": result })))
}

/// The URL a browser uses to reach the terminal. The terminal proxies market data at `/md/*`
/// and order entry at `/demo/api/*`; the manager never calls the engine itself.
fn trading_terminal_url(terminal: &TradingTerminal, cell: Option<&str>) -> String {
    let configured = terminal.spec.ingress.trim().trim_end_matches('.');
    let host = if configured.is_empty() {
        // The renderer advertises `terminal.<cell>` for an unset Ingress host.
        match cell {
            Some(cell) => format!("terminal.{cell}"),
            None => {
                return format!(
                    "http://{}.{}.svc.cluster.local:{}/",
                    dns_label(&terminal.name),
                    terminal.namespace,
                    terminal.spec.port
                );
            }
        }
    } else {
        configured.to_string()
    };
    let scheme = if terminal.spec.tls_secret.trim().is_empty() {
        "http"
    } else {
        "https"
    };
    format!("{scheme}://{host}/")
}

fn trading_terminal_upstreams(terminal: &TradingTerminal) -> Value {
    json!({
        "marketData": terminal.spec.md_upstream,
        "orderDesk": terminal.spec.desk_upstream,
        "dns": terminal.spec.dns_upstream,
    })
}

/// Stateless SPA terminals, with the advertised URL and proxied upstreams for each one.
async fn ledger_services(
    State(store): State<Arc<Store>>,
    Query(query): Query<ListQuery>,
) -> Json<Value> {
    let catalog = store.snapshot();
    let tokens = search_tokens(&query);
    let mut groups: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut items = Vec::new();
    for service in catalog.ledger_services.values() {
        let phase = if service.spec.paused {
            "Paused".to_string()
        } else {
            format!("{:?}", service.status.phase)
        };
        let state = if service.spec.paused {
            "paused"
        } else {
            "active"
        };
        if !optional_filter_matches(&query.phase, &phase)
            || !optional_filter_matches(&query.state, state)
        {
            continue;
        }
        let haystack = format!(
            "{} {} {} {} {}",
            service.name,
            service.spec.cell,
            service.spec.image,
            service.spec.instance_prefix,
            service
                .spec
                .targets
                .iter()
                .map(|target| format!("{} {}", target.target, target.engine_addr))
                .collect::<Vec<_>>()
                .join(" ")
        );
        if !matches_tokens(&tokens, &haystack) {
            continue;
        }
        count_group(&mut groups, "phase", &phase);
        count_group(&mut groups, "state", state);
        items.push(serde_json::to_value(service).unwrap_or(Value::Null));
    }
    Json(paged_list(items, &query, groups))
}

fn validate_ledger_service_spec(service: &LedgerService) -> Result<(), ApiError> {
    if service.name.trim().is_empty() {
        return Err(ApiError::bad_request(
            "invalid_name",
            "ledger-service name is required",
        ));
    }
    if service.spec.cell.trim().is_empty() {
        return Err(ApiError::bad_request(
            "cell_required",
            "spec.cell is required",
        ));
    }
    if service.spec.image.trim().is_empty() {
        return Err(ApiError::bad_request(
            "image_required",
            "spec.image is required",
        ));
    }
    if service.spec.image.chars().any(char::is_whitespace) {
        return Err(ApiError::bad_request(
            "invalid_image",
            "spec.image must be one image reference without whitespace",
        ));
    }
    if service.spec.replicas == 0
        || service.spec.replicas.is_multiple_of(2)
        || service.spec.replicas > 9
    {
        return Err(ApiError::bad_request(
            "invalid_replicas",
            "spec.replicas must be an odd number from 1 to 9",
        ));
    }
    if service.spec.api_port < 1024 || service.spec.api_port == u16::MAX - 2 {
        return Err(ApiError::bad_request(
            "invalid_port",
            "spec.apiPort must leave room for the derived raft and status ports",
        ));
    }
    if service.spec.instance_prefix.trim().is_empty() {
        return Err(ApiError::bad_request(
            "invalid_instance_prefix",
            "spec.instancePrefix is required",
        ));
    }
    if service.spec.storage.size.trim().is_empty() {
        return Err(ApiError::bad_request(
            "storage_required",
            "spec.storage.size is required",
        ));
    }
    let mut targets = BTreeSet::new();
    for target in &service.spec.targets {
        if target.engine_addr.trim().is_empty() {
            return Err(ApiError::bad_request(
                "invalid_target",
                format!("target {} has an empty engineAddr", target.target),
            ));
        }
        if !targets.insert(target.target) {
            return Err(ApiError::bad_request(
                "duplicate_target",
                format!("target {} is declared more than once", target.target),
            ));
        }
    }
    Ok(())
}

async fn create_ledger_service(
    State(store): State<Arc<Store>>,
    Json(mut service): Json<LedgerService>,
) -> Result<Json<Value>, ApiError> {
    service.name = service.name.trim().to_string();
    validate_ledger_service_spec(&service)?;
    let name = service.name.clone();
    store
        .mutate(|catalog| {
            if !catalog.cells.contains_key(&service.spec.cell) {
                return Err(ApiError::bad_request(
                    "unknown_cell",
                    format!("cell {} is not in the catalog", service.spec.cell),
                ));
            }
            if service.namespace.is_empty() {
                service.namespace = catalog
                    .cells
                    .get(&service.spec.cell)
                    .map(|cell| cell.namespace.clone())
                    .unwrap_or_default();
            }
            if catalog.ledger_services.contains_key(&name) {
                return Err(ApiError::bad_request(
                    "duplicate_name",
                    format!("ledger service {name} already exists"),
                ));
            }
            catalog
                .ledger_services
                .insert(name.clone(), service.clone());
            let report = validate_catalog(catalog);
            let mut scope = BTreeSet::new();
            scope.insert(name.clone());
            let scoped = report.scoped(&scope);
            if !scoped.is_ok() {
                return Err(ApiError::unprocessable(scoped));
            }
            catalog.audit(
                "api",
                "create-ledger-service",
                &name,
                format!(
                    "created ledger service in cell {} ({} voters, api port {}, {} targets)",
                    service.spec.cell,
                    service.spec.replicas,
                    service.spec.api_port,
                    service.spec.targets.len()
                ),
            );
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "ledgerService": service })))
}

async fn ledger_service_detail(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let service = catalog.ledger_services.get(&name).ok_or_else(|| {
        ApiError::not_found(
            "ledger_service_not_found",
            format!("unknown ledger service {name}"),
        )
    })?;
    let report = validate_catalog(&catalog);
    let mut scope = BTreeSet::new();
    scope.insert(name.clone());
    let api = format!(
        "{}.{}.svc.cluster.local:{}",
        dns_label(&service.name),
        service.namespace,
        service.spec.api_port
    );
    let raft = format!(
        "{}-headless.{}.svc.cluster.local:{}",
        dns_label(&service.name),
        service.namespace,
        service.spec.api_port.saturating_add(1)
    );
    let status = format!(
        "{}.{}.svc.cluster.local:{}",
        dns_label(&service.name),
        service.namespace,
        service.spec.api_port.saturating_add(2)
    );
    Ok(Json(json!({
        "ledgerService": service,
        "resourceVersion": store.object_resource_version(CrdKind::LedgerService, &service.namespace, &name),
        "urls": {
            "api": api,
            "raft": raft,
            "status": status,
            "console": format!("/api/v1/ledger-services/{name}/console/"),
        },
        "validation": report.scoped(&scope),
    })))
}

async fn ledger_service_manifests(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let objects = render_ledger_service(&catalog, &name, None)?;
    let mut list = as_list(objects);
    list["metadata"] = json!({
        "name": format!("{name}-manifests"),
        "annotations": { "matching.io/rendered-by": "k8s_control_plane" },
    });
    Ok(Json(list))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScaleLedgerServiceRequest {
    replicas: u16,
}

async fn scale_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(request): Json<ScaleLedgerServiceRequest>,
) -> Result<Json<Value>, ApiError> {
    if request.replicas == 0 || request.replicas % 2 == 0 || request.replicas > 9 {
        return Err(ApiError::bad_request(
            "invalid_replicas",
            "replicas must be an odd number from 1 to 9",
        ));
    }
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let service = catalog.ledger_services.get(&name).cloned().ok_or_else(|| {
                ApiError::not_found(
                    "ledger_service_not_found",
                    format!("unknown ledger service {name}"),
                )
            })?;
            if service.spec.paused {
                return Err(ApiError::conflict(
                    "ledger_service_paused",
                    format!("ledger service {name} is paused; resume it before scaling"),
                ));
            }
            if request.replicas != service.spec.replicas {
                return Err(ApiError::conflict(
                    "ledger_membership_manual",
                    format!(
                        "changing a ledger voter set requires add-learner/change-membership; use ledger-cli on {name} or create a new cell"
                    ),
                ));
            }
            catalog.audit(
                "api",
                "scale-ledger-service",
                &name,
                format!(
                    "unchanged; voter count {} requires explicit Raft membership operations",
                    request.replicas
                ),
            );
            result = json!({
                "ledgerService": name,
                "replicas": request.replicas,
                "changed": false,
                "notes": ["the voter count is unchanged; membership changes are explicit Raft operations"],
            });
            Ok(())
        })
        .await?;
    Ok(Json(result))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpgradeLedgerServiceRequest {
    image: String,
}

async fn upgrade_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(request): Json<UpgradeLedgerServiceRequest>,
) -> Result<Json<Value>, ApiError> {
    let image = request.image.trim().to_string();
    if image.is_empty() {
        return Err(ApiError::bad_request(
            "image_required",
            "target image must not be empty",
        ));
    }
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let service = catalog.ledger_services.get(&name).cloned().ok_or_else(|| {
                ApiError::not_found(
                    "ledger_service_not_found",
                    format!("unknown ledger service {name}"),
                )
            })?;
            if service.spec.paused {
                return Err(ApiError::conflict(
                    "ledger_service_paused",
                    format!("ledger service {name} is paused; resume it before changing the image"),
                ));
            }
            if service.spec.image == image {
                catalog.audit(
                    "api",
                    "upgrade-ledger-service",
                    &name,
                    format!("unchanged; ledger service {name} already has image {image}"),
                );
                result = json!({
                    "ledgerService": name,
                    "image": image,
                    "changed": false,
                    "steps": [],
                    "notes": ["the ledger service already has this image"],
                });
                return Ok(());
            }
            if let Some(target) = catalog.ledger_services.get_mut(&name) {
                target.spec.image = image.clone();
                target.status.previous_image = Some(service.spec.image.clone());
                target.status.phase = crate::model::Phase::Pending;
                target.status.message =
                    "image update requested; operator rolling the ledger voters".to_string();
                target.status.conditions.clear();
            }
            let report = validate_catalog(catalog);
            let mut scope = BTreeSet::new();
            scope.insert(name.clone());
            let scoped = report.scoped(&scope);
            if !scoped.is_ok() {
                return Err(ApiError::unprocessable(scoped));
            }
            catalog.audit(
                "api",
                "upgrade-ledger-service",
                &name,
                format!(
                    "{image} on ledger service {name}; previous {}; rolling voters",
                    service.spec.image
                ),
            );
            result = json!({
                "ledgerService": name,
                "image": image,
                "previousImage": service.spec.image,
                "changed": true,
                "steps": [
                    "apply the new ledger image to the StatefulSet",
                    "delete one voter at a time, followers first, and wait for Ready",
                    "verify the API Service and /ready on every voter"
                ],
            });
            Ok(())
        })
        .await?;
    Ok(Json(result))
}

async fn rollback_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let service = catalog.ledger_services.get(&name).cloned().ok_or_else(|| {
                ApiError::not_found(
                    "ledger_service_not_found",
                    format!("unknown ledger service {name}"),
                )
            })?;
            if service.spec.paused {
                return Err(ApiError::conflict(
                    "ledger_service_paused",
                    format!("ledger service {name} is paused; resume it before rolling back"),
                ));
            }
            let Some(previous_image) = service
                .status
                .previous_image
                .clone()
                .filter(|image| !image.trim().is_empty())
            else {
                return Err(ApiError::conflict(
                    "no_previous_image",
                    format!("ledger service {name} has no previous image to roll back to"),
                ));
            };
            if let Some(target) = catalog.ledger_services.get_mut(&name) {
                target.spec.image = previous_image.clone();
                target.status.previous_image = Some(service.spec.image.clone());
                target.status.phase = crate::model::Phase::Pending;
                target.status.message =
                    "rollback requested; operator rolling the ledger voters".to_string();
                target.status.conditions.clear();
            }
            let report = validate_catalog(catalog);
            let mut scope = BTreeSet::new();
            scope.insert(name.clone());
            let scoped = report.scoped(&scope);
            if !scoped.is_ok() {
                return Err(ApiError::unprocessable(scoped));
            }
            catalog.audit(
                "api",
                "rollback-ledger-service",
                &name,
                format!(
                    "rolled back ledger service from {} to {previous_image}; rolling voters",
                    service.spec.image
                ),
            );
            result = json!({
                "ledgerService": name,
                "image": previous_image,
                "previousImage": service.spec.image,
                "changed": true,
                "steps": [
                    "restore the previous image",
                    "roll one voter at a time, followers first, and wait for Ready",
                    "verify /ready on every voter"
                ],
            });
            Ok(())
        })
        .await?;
    Ok(Json(result))
}

async fn perp_ledger_services(
    State(store): State<Arc<Store>>,
    Query(query): Query<ListQuery>,
) -> Json<Value> {
    let catalog = store.snapshot();
    let tokens = search_tokens(&query);
    let mut groups: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut items = Vec::new();
    for service in catalog.perp_ledger_services.values() {
        let phase = if service.spec.paused {
            "Paused".to_string()
        } else {
            format!("{:?}", service.status.phase)
        };
        let state = if service.spec.paused {
            "paused"
        } else {
            "active"
        };
        if !optional_filter_matches(&query.phase, &phase)
            || !optional_filter_matches(&query.state, state)
        {
            continue;
        }
        let haystack = format!(
            "{} {} {} {} {} {}",
            service.name,
            service.spec.cell,
            service.spec.image,
            service.spec.spot_ledger,
            service.spec.instance_prefix,
            service
                .spec
                .markets
                .iter()
                .map(|market| market.symbol.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        );
        if !matches_tokens(&tokens, &haystack) {
            continue;
        }
        count_group(&mut groups, "phase", &phase);
        count_group(&mut groups, "state", state);
        items.push(serde_json::to_value(service).unwrap_or(Value::Null));
    }
    Json(paged_list(items, &query, groups))
}

fn validate_perp_ledger_service_spec(service: &PerpLedgerService) -> Result<(), ApiError> {
    if service.name.trim().is_empty() {
        return Err(ApiError::bad_request(
            "invalid_name",
            "perp-ledger-service name is required",
        ));
    }
    if service.spec.cell.trim().is_empty() {
        return Err(ApiError::bad_request(
            "cell_required",
            "spec.cell is required",
        ));
    }
    if service.spec.image.trim().is_empty() {
        return Err(ApiError::bad_request(
            "image_required",
            "spec.image is required",
        ));
    }
    if service.spec.image.chars().any(char::is_whitespace) {
        return Err(ApiError::bad_request(
            "invalid_image",
            "spec.image must be one image reference without whitespace",
        ));
    }
    if service.spec.replicas == 0
        || service.spec.replicas.is_multiple_of(2)
        || service.spec.replicas > 9
    {
        return Err(ApiError::bad_request(
            "invalid_replicas",
            "spec.replicas must be an odd number from 1 to 9",
        ));
    }
    if service.spec.api_port < 1024 || service.spec.api_port == u16::MAX {
        return Err(ApiError::bad_request(
            "invalid_port",
            "spec.apiPort must leave room for the derived raft port",
        ));
    }
    if service.spec.instance_prefix.trim().is_empty() {
        return Err(ApiError::bad_request(
            "invalid_instance_prefix",
            "spec.instancePrefix is required",
        ));
    }
    if service.spec.storage.size.trim().is_empty() {
        return Err(ApiError::bad_request(
            "storage_required",
            "spec.storage.size is required",
        ));
    }
    if service.spec.spot_ledger.trim().is_empty() {
        return Err(ApiError::bad_request(
            "spot_ledger_required",
            "spec.spotLedger is required",
        ));
    }
    if service.spec.markets.is_empty() {
        return Err(ApiError::bad_request(
            "markets_required",
            "declare at least one perp market",
        ));
    }
    if service.spec.workers.page_limit == 0 || service.spec.workers.page_limit > 128 {
        return Err(ApiError::bad_request(
            "invalid_page_limit",
            "spec.workers.pageLimit must be 1..=128",
        ));
    }
    if service.spec.workers.poll_ms > 60_000 {
        return Err(ApiError::bad_request(
            "invalid_poll_ms",
            "spec.workers.pollMs must be at most 60000",
        ));
    }
    Ok(())
}

async fn create_perp_ledger_service(
    State(store): State<Arc<Store>>,
    Json(mut service): Json<PerpLedgerService>,
) -> Result<Json<Value>, ApiError> {
    service.name = service.name.trim().to_string();
    validate_perp_ledger_service_spec(&service)?;
    let name = service.name.clone();
    store
        .mutate(|catalog| {
            if !catalog.cells.contains_key(&service.spec.cell) {
                return Err(ApiError::bad_request(
                    "unknown_cell",
                    format!("cell {} is not in the catalog", service.spec.cell),
                ));
            }
            if service.namespace.is_empty() {
                service.namespace = catalog
                    .cells
                    .get(&service.spec.cell)
                    .map(|cell| cell.namespace.clone())
                    .unwrap_or_default();
            }
            if catalog.perp_ledger_services.contains_key(&name) {
                return Err(ApiError::bad_request(
                    "duplicate_name",
                    format!("perp ledger service {name} already exists"),
                ));
            }
            catalog
                .perp_ledger_services
                .insert(name.clone(), service.clone());
            let report = validate_catalog(catalog);
            let mut scope = BTreeSet::new();
            scope.insert(name.clone());
            let scoped = report.scoped(&scope);
            if !scoped.is_ok() {
                return Err(ApiError::unprocessable(scoped));
            }
            catalog.audit(
                "api",
                "create-perp-ledger-service",
                &name,
                format!(
                    "created perp ledger service in cell {} ({} voters, api port {}, {} markets, spot ledger {})",
                    service.spec.cell,
                    service.spec.replicas,
                    service.spec.api_port,
                    service.spec.markets.len(),
                    service.spec.spot_ledger
                ),
            );
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "perpLedgerService": service })))
}

async fn perp_ledger_service_detail(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let service = catalog.perp_ledger_services.get(&name).ok_or_else(|| {
        ApiError::not_found(
            "perp_ledger_service_not_found",
            format!("unknown perp ledger service {name}"),
        )
    })?;
    let report = validate_catalog(&catalog);
    let mut scope = BTreeSet::new();
    scope.insert(name.clone());
    let api = format!(
        "{}.{}.svc.cluster.local:{}",
        dns_label(&service.name),
        service.namespace,
        service.spec.api_port
    );
    let raft = format!(
        "{}-headless.{}.svc.cluster.local:{}",
        dns_label(&service.name),
        service.namespace,
        service.spec.api_port.saturating_add(1)
    );
    let spot = catalog
        .ledger_services
        .get(&service.spec.spot_ledger)
        .map(|spot| {
            format!(
                "{}.{}.svc.cluster.local:{}",
                dns_label(&spot.name),
                spot.namespace,
                spot.spec.api_port
            )
        });
    Ok(Json(json!({
        "perpLedgerService": service,
        "resourceVersion": store.object_resource_version(CrdKind::PerpLedgerService, &service.namespace, &name),
        "urls": {
            "api": api,
            "raft": raft,
            "spotLedger": spot,
            "console": format!("/api/v1/perp-ledger-services/{name}/console/"),
        },
        "validation": report.scoped(&scope),
    })))
}

async fn perp_ledger_service_manifests(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let objects = render_perp_ledger_service(&catalog, &name, None)?;
    let mut list = as_list(objects);
    list["metadata"] = json!({
        "name": format!("{name}-manifests"),
        "annotations": { "matching.io/rendered-by": "k8s_control_plane" },
    });
    Ok(Json(list))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpgradePerpLedgerServiceRequest {
    image: String,
}

async fn upgrade_perp_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(request): Json<UpgradePerpLedgerServiceRequest>,
) -> Result<Json<Value>, ApiError> {
    let image = request.image.trim().to_string();
    if image.is_empty() {
        return Err(ApiError::bad_request(
            "image_required",
            "target image must not be empty",
        ));
    }
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let service = catalog
                .perp_ledger_services
                .get(&name)
                .cloned()
                .ok_or_else(|| {
                    ApiError::not_found(
                        "perp_ledger_service_not_found",
                        format!("unknown perp ledger service {name}"),
                    )
                })?;
            if service.spec.paused {
                return Err(ApiError::conflict(
                    "perp_ledger_service_paused",
                    format!(
                        "perp ledger service {name} is paused; resume it before changing the image"
                    ),
                ));
            }
            if service.spec.image == image {
                catalog.audit(
                    "api",
                    "upgrade-perp-ledger-service",
                    &name,
                    format!("unchanged; perp ledger service {name} already has image {image}"),
                );
                result = json!({
                    "perpLedgerService": name,
                    "image": image,
                    "changed": false,
                    "steps": [],
                    "notes": ["the perp ledger service already has this image"],
                });
                return Ok(());
            }
            if let Some(target) = catalog.perp_ledger_services.get_mut(&name) {
                target.spec.image = image.clone();
                target.status.previous_image = Some(service.spec.image.clone());
                target.status.phase = crate::model::Phase::Pending;
                target.status.message =
                    "image update requested; operator rolling the perp ledger voters".to_string();
                target.status.conditions.clear();
            }
            let report = validate_catalog(catalog);
            let mut scope = BTreeSet::new();
            scope.insert(name.clone());
            let scoped = report.scoped(&scope);
            if !scoped.is_ok() {
                return Err(ApiError::unprocessable(scoped));
            }
            catalog.audit(
                "api",
                "upgrade-perp-ledger-service",
                &name,
                format!(
                    "{image} on perp ledger service {name}; previous {}; rolling voters",
                    service.spec.image
                ),
            );
            result = json!({
                "perpLedgerService": name,
                "image": image,
                "previousImage": service.spec.image,
                "changed": true,
                "steps": [
                    "apply the new perp-ledger image to the StatefulSet",
                    "delete one voter at a time and wait for readiness",
                    "verify the API Service and perp instrument bootstrap"
                ],
            });
            Ok(())
        })
        .await?;
    Ok(Json(result))
}

async fn rollback_perp_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let service = catalog
                .perp_ledger_services
                .get(&name)
                .cloned()
                .ok_or_else(|| {
                    ApiError::not_found(
                        "perp_ledger_service_not_found",
                        format!("unknown perp ledger service {name}"),
                    )
                })?;
            if service.spec.paused {
                return Err(ApiError::conflict(
                    "perp_ledger_service_paused",
                    format!("perp ledger service {name} is paused; resume it before rolling back"),
                ));
            }
            let Some(previous_image) = service
                .status
                .previous_image
                .clone()
                .filter(|image| !image.trim().is_empty())
            else {
                return Err(ApiError::conflict(
                    "no_previous_image",
                    format!("perp ledger service {name} has no previous image to roll back to"),
                ));
            };
            if let Some(target) = catalog.perp_ledger_services.get_mut(&name) {
                target.spec.image = previous_image.clone();
                target.status.previous_image = Some(service.spec.image.clone());
                target.status.phase = crate::model::Phase::Pending;
                target.status.message =
                    "rollback requested; operator rolling the perp ledger voters".to_string();
                target.status.conditions.clear();
            }
            let report = validate_catalog(catalog);
            let mut scope = BTreeSet::new();
            scope.insert(name.clone());
            let scoped = report.scoped(&scope);
            if !scoped.is_ok() {
                return Err(ApiError::unprocessable(scoped));
            }
            catalog.audit(
                "api",
                "rollback-perp-ledger-service",
                &name,
                format!(
                    "rolled back perp ledger service from {} to {previous_image}; rolling voters",
                    service.spec.image
                ),
            );
            result = json!({
                "perpLedgerService": name,
                "image": previous_image,
                "previousImage": service.spec.image,
                "changed": true,
                "steps": [
                    "restore the previous image",
                    "roll one voter at a time, followers first, and wait for Ready",
                    "verify /api Service and /ready on every voter"
                ],
            });
            Ok(())
        })
        .await?;
    Ok(Json(result))
}

async fn delivery_ledger_services(
    State(store): State<Arc<Store>>,
    Query(query): Query<ListQuery>,
) -> Json<Value> {
    let catalog = store.snapshot();
    let tokens = search_tokens(&query);
    let mut groups: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut items = Vec::new();
    for service in catalog.delivery_ledger_services.values() {
        let phase = if service.spec.paused {
            "Paused".to_string()
        } else {
            format!("{:?}", service.status.phase)
        };
        let state = if service.spec.paused {
            "paused"
        } else {
            "active"
        };
        if !optional_filter_matches(&query.phase, &phase)
            || !optional_filter_matches(&query.state, state)
        {
            continue;
        }
        let contracts = service
            .spec
            .contracts
            .iter()
            .map(|contract| {
                format!(
                    "{} {}",
                    contract.symbol,
                    contract.display_alias.as_deref().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        let haystack = format!(
            "{} {} {} {} {} {} {}",
            service.name,
            service.spec.cell,
            service.spec.image,
            service.spec.spot_ledger,
            service.spec.asset,
            service.spec.instance_prefix,
            contracts
        );
        if !matches_tokens(&tokens, &haystack) {
            continue;
        }
        count_group(&mut groups, "phase", &phase);
        count_group(&mut groups, "state", state);
        items.push(serde_json::to_value(service).unwrap_or(Value::Null));
    }
    Json(paged_list(items, &query, groups))
}

fn validate_delivery_ledger_service_spec(service: &DeliveryLedgerService) -> Result<(), ApiError> {
    if service.name.trim().is_empty() {
        return Err(ApiError::bad_request(
            "invalid_name",
            "delivery-ledger-service name is required",
        ));
    }
    if service.spec.cell.trim().is_empty() {
        return Err(ApiError::bad_request(
            "cell_required",
            "spec.cell is required",
        ));
    }
    if service.spec.image.trim().is_empty() {
        return Err(ApiError::bad_request(
            "image_required",
            "spec.image is required",
        ));
    }
    if service.spec.image.chars().any(char::is_whitespace) {
        return Err(ApiError::bad_request(
            "invalid_image",
            "spec.image must be one image reference without whitespace",
        ));
    }
    if service.spec.replicas == 0
        || service.spec.replicas.is_multiple_of(2)
        || service.spec.replicas > 9
    {
        return Err(ApiError::bad_request(
            "invalid_replicas",
            "spec.replicas must be an odd number from 1 to 9",
        ));
    }
    if service.spec.api_port < 1024 || u32::from(service.spec.api_port) + 2 > u32::from(u16::MAX) {
        return Err(ApiError::bad_request(
            "invalid_port",
            "spec.apiPort must leave room for the derived raft and status ports",
        ));
    }
    if service.spec.instance_prefix.trim().is_empty() {
        return Err(ApiError::bad_request(
            "invalid_instance_prefix",
            "spec.instancePrefix is required",
        ));
    }
    if service.spec.storage.size.trim().is_empty() {
        return Err(ApiError::bad_request(
            "storage_required",
            "spec.storage.size is required",
        ));
    }
    if service.spec.spot_ledger.trim().is_empty() {
        return Err(ApiError::bad_request(
            "spot_ledger_required",
            "spec.spotLedger is required",
        ));
    }
    if service.spec.asset.trim().is_empty() {
        return Err(ApiError::bad_request(
            "asset_required",
            "spec.asset is required",
        ));
    }
    let listing_enabled = service
        .spec
        .listing
        .as_ref()
        .is_some_and(|listing| listing.enabled);
    if service.spec.contracts.is_empty() && !listing_enabled {
        return Err(ApiError::bad_request(
            "contracts_required",
            "declare at least one delivery contract or enable spec.listing",
        ));
    }
    if service
        .spec
        .retired_contracts
        .iter()
        .any(|retired| retired.contract == 0)
    {
        return Err(ApiError::bad_request(
            "invalid_retired_contract",
            "spec.retiredContracts contract ids must be positive",
        ));
    }
    if let Some(contract) = service.spec.contracts.iter().find(|contract| {
        let price = contract.admin_close_price.trim();
        !price.is_empty()
            && (!crate::validate::is_positive_decimal(price)
                || price
                    .chars()
                    .any(|character| !character.is_ascii_digit() && character != '.'))
    }) {
        return Err(ApiError::bad_request(
            "invalid_admin_close_price",
            format!(
                "contract {} adminClosePrice must be a positive decimal",
                contract.contract
            ),
        ));
    }
    if let Some(listing) = service.spec.listing.as_ref().filter(|_| listing_enabled)
        && let Err(message) = crate::delivery_plan::validate_listing(listing)
    {
        return Err(ApiError::bad_request(
            "delivery_ledger_service_listing",
            message,
        ));
    }
    if service.spec.workers.page_limit == 0 || service.spec.workers.page_limit > 128 {
        return Err(ApiError::bad_request(
            "invalid_page_limit",
            "spec.workers.pageLimit must be 1..=128",
        ));
    }
    if service.spec.workers.poll_ms > 60_000 {
        return Err(ApiError::bad_request(
            "invalid_poll_ms",
            "spec.workers.pollMs must be at most 60000",
        ));
    }
    Ok(())
}

async fn create_delivery_ledger_service(
    State(store): State<Arc<Store>>,
    Json(mut service): Json<DeliveryLedgerService>,
) -> Result<Json<Value>, ApiError> {
    service.name = service.name.trim().to_string();
    validate_delivery_ledger_service_spec(&service)?;
    let name = service.name.clone();
    store
        .mutate(|catalog| {
            if !catalog.cells.contains_key(&service.spec.cell) {
                return Err(ApiError::bad_request(
                    "unknown_cell",
                    format!("cell {} is not in the catalog", service.spec.cell),
                ));
            }
            if service.namespace.is_empty() {
                service.namespace = catalog
                    .cells
                    .get(&service.spec.cell)
                    .map(|cell| cell.namespace.clone())
                    .unwrap_or_default();
            }
            if catalog.delivery_ledger_services.contains_key(&name) {
                return Err(ApiError::bad_request(
                    "duplicate_name",
                    format!("delivery ledger service {name} already exists"),
                ));
            }
            catalog
                .delivery_ledger_services
                .insert(name.clone(), service.clone());
            let report = validate_catalog(catalog);
            let scope = BTreeSet::from([name.clone()]);
            let scoped = report.scoped(&scope);
            if !scoped.is_ok() {
                return Err(ApiError::unprocessable(scoped));
            }
            render_delivery_ledger_service(catalog, &name, None)?;
            catalog.audit(
                "api",
                "create-delivery-ledger-service",
                &name,
                format!(
                    "created delivery ledger service in cell {} ({} voters, api port {}, {} contracts, asset {}, spot ledger {})",
                    service.spec.cell,
                    service.spec.replicas,
                    service.spec.api_port,
                    service.spec.contracts.len(),
                    service.spec.asset,
                    service.spec.spot_ledger
                ),
            );
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "deliveryLedgerService": service })))
}

async fn delivery_ledger_service_detail(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let service = catalog.delivery_ledger_services.get(&name).ok_or_else(|| {
        ApiError::not_found(
            "delivery_ledger_service_not_found",
            format!("unknown delivery ledger service {name}"),
        )
    })?;
    let report = validate_catalog(&catalog);
    let scope = BTreeSet::from([name.clone()]);
    let namespace = if service.namespace.is_empty() {
        catalog
            .cells
            .get(&service.spec.cell)
            .map(|cell| cell.namespace.clone())
            .unwrap_or_default()
    } else {
        service.namespace.clone()
    };
    let label = dns_label(&service.name);
    let api = format!(
        "{}.{}.svc.cluster.local:{}",
        label, namespace, service.spec.api_port
    );
    let raft = format!(
        "{}-headless.{}.svc.cluster.local:{}",
        label,
        namespace,
        service.spec.api_port.saturating_add(1)
    );
    let mark = format!(
        "{}-mark.{}.svc.cluster.local:{}",
        label,
        namespace,
        crate::model::DELIVERY_MARK_PORT
    );
    let spot = catalog
        .ledger_services
        .get(&service.spec.spot_ledger)
        .map(|spot| {
            format!(
                "{}.{}.svc.cluster.local:{}",
                dns_label(&spot.name),
                spot.namespace,
                spot.spec.api_port
            )
        });
    Ok(Json(json!({
        "deliveryLedgerService": service,
        "resourceVersion": store.object_resource_version(CrdKind::DeliveryLedgerService, &service.namespace, &name),
        "urls": {
            "api": api,
            "raft": raft,
            "mark": mark,
            "spotLedger": spot,
            "console": format!("/api/v1/delivery-ledger-services/{name}/console/"),
        },
        "validation": report.scoped(&scope),
    })))
}

async fn delivery_ledger_service_manifests(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let objects = render_delivery_ledger_service(&catalog, &name, None)?;
    let mut list = as_list(objects);
    list["metadata"] = json!({
        "name": format!("{name}-manifests"),
        "annotations": { "matching.io/rendered-by": "k8s_control_plane" },
    });
    Ok(Json(list))
}

async fn update_delivery_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(mut service): Json<DeliveryLedgerService>,
) -> Result<Json<Value>, ApiError> {
    let body_name = service.name.trim();
    if !body_name.is_empty() && body_name != name {
        return Err(ApiError::bad_request(
            "name_mismatch",
            format!("body name {body_name} does not match path name {name}"),
        ));
    }
    service.name = name.clone();
    validate_delivery_ledger_service_spec(&service)?;
    let baseline = validate_catalog(&store.snapshot());
    let mut updated = None;
    store
        .mutate(|catalog| {
            let existing = catalog
                .delivery_ledger_services
                .get(&name)
                .cloned()
                .ok_or_else(|| {
                    ApiError::not_found(
                        "delivery_ledger_service_not_found",
                        format!("unknown delivery ledger service {name}"),
                    )
                })?;
            if service.namespace.trim().is_empty() {
                service.namespace = existing.namespace.clone();
            }
            service.status = existing.status.clone();
            catalog
                .delivery_ledger_services
                .insert(name.clone(), service.clone());
            let report = validate_catalog(catalog)
                .new_issues_since(&baseline)
                .scoped(&BTreeSet::from([name.clone()]));
            if !report.is_ok() {
                return Err(ApiError::unprocessable(report));
            }
            render_delivery_ledger_service(catalog, &name, None)?;
            catalog.audit(
                "api",
                "update-delivery-ledger-service",
                &name,
                format!(
                    "updated delivery ledger spec ({} replicas, {} contracts, asset {})",
                    service.spec.replicas,
                    service.spec.contracts.len(),
                    service.spec.asset
                ),
            );
            updated = Some(service.clone());
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "deliveryLedgerService": updated })))
}

async fn delete_delivery_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Query(query): Query<DeleteResourceQuery>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_delete_confirmation(&name, &query, &headers, "delivery ledger service")?;
    store
        .mutate(|catalog| {
            let removed = catalog
                .delivery_ledger_services
                .remove(&name)
                .ok_or_else(|| {
                    ApiError::not_found(
                        "delivery_ledger_service_not_found",
                        format!("unknown delivery ledger service {name}"),
                    )
                })?;
            catalog.audit(
                "api",
                "delete-delivery-ledger-service",
                &name,
                format!(
                    "deleted delivery ledger service in cell {} ({} voters, {} contracts)",
                    removed.spec.cell,
                    removed.spec.replicas,
                    removed.spec.contracts.len()
                ),
            );
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "deleted": name })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpgradeDeliveryLedgerServiceRequest {
    image: String,
    #[serde(default)]
    release: Option<DeliveryLedgerRelease>,
}

async fn upgrade_delivery_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(request): Json<UpgradeDeliveryLedgerServiceRequest>,
) -> Result<Json<Value>, ApiError> {
    let image = request.image.trim().to_string();
    if image.is_empty() {
        return Err(ApiError::bad_request(
            "image_required",
            "target image must not be empty",
        ));
    }
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let service = catalog
                .delivery_ledger_services
                .get(&name)
                .cloned()
                .ok_or_else(|| {
                    ApiError::not_found(
                        "delivery_ledger_service_not_found",
                        format!("unknown delivery ledger service {name}"),
                    )
                })?;
            if service.spec.paused {
                return Err(ApiError::conflict(
                    "delivery_ledger_service_paused",
                    format!(
                        "delivery ledger service {name} is paused; resume it before upgrading"
                    ),
                ));
            }
            if let Some(release) = request.release
                && !service.spec.release.can_roll_to(&release)
            {
                return Err(ApiError::conflict(
                    "delivery_ledger_release_incompatible",
                    format!(
                        "wire/snapshot {}/{} cannot roll to {}/{}; upgrade all delivery voters and workers together or stop the group",
                        service.spec.release.wire_version,
                        service.spec.release.snapshot_version,
                        release.wire_version,
                        release.snapshot_version,
                    ),
                ));
            }
            if service.spec.image == image && request.release.is_none() {
                catalog.audit(
                    "api",
                    "upgrade-delivery-ledger-service",
                    &name,
                    format!(
                        "unchanged; delivery ledger service {name} already has image {image}"
                    ),
                );
                result = json!({
                    "deliveryLedgerService": name,
                    "image": image,
                    "changed": false,
                    "steps": [],
                    "notes": ["the delivery ledger service already has this image"],
                });
                return Ok(());
            }
            if let Some(target) = catalog.delivery_ledger_services.get_mut(&name) {
                target.spec.image = image.clone();
                if let Some(release) = request.release {
                    target.spec.release = release;
                }
                target.status.previous_image = Some(service.spec.image.clone());
                target.status.phase = crate::model::Phase::Pending;
                target.status.message =
                    "image update requested; operator rolling the delivery voters".to_string();
                target.status.conditions.clear();
            }
            render_delivery_ledger_service(catalog, &name, None)?;
            catalog.audit(
                "api",
                "upgrade-delivery-ledger-service",
                &name,
                format!(
                    "{image} on delivery ledger service {name}; previous {}; rolling voters together",
                    service.spec.image
                ),
            );
            result = json!({
                "deliveryLedgerService": name,
                "image": image,
                "previousImage": service.spec.image,
                "changed": true,
                "steps": [
                    "apply the new delivery-ledger image to the StatefulSet and worker supervisor",
                    "delete voters one at a time only while the group stays quorate",
                    "verify /api Service, /ready and the contract bootstrap"
                ],
            });
            Ok(())
        })
        .await?;
    Ok(Json(result))
}

async fn rollback_delivery_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let service = catalog
                .delivery_ledger_services
                .get(&name)
                .cloned()
                .ok_or_else(|| {
                    ApiError::not_found(
                        "delivery_ledger_service_not_found",
                        format!("unknown delivery ledger service {name}"),
                    )
                })?;
            if service.spec.paused {
                return Err(ApiError::conflict(
                    "delivery_ledger_service_paused",
                    format!(
                        "delivery ledger service {name} is paused; resume it before rolling back"
                    ),
                ));
            }
            let Some(previous_image) = service
                .status
                .previous_image
                .clone()
                .filter(|image| !image.trim().is_empty())
            else {
                return Err(ApiError::conflict(
                    "no_previous_image",
                    format!(
                        "delivery ledger service {name} has no previous image to roll back to"
                    ),
                ));
            };
            if let Some(target) = catalog.delivery_ledger_services.get_mut(&name) {
                target.spec.image = previous_image.clone();
                target.status.previous_image = Some(service.spec.image.clone());
                target.status.phase = crate::model::Phase::Pending;
                target.status.message =
                    "rollback requested; operator rolling the delivery voters".to_string();
                target.status.conditions.clear();
            }
            render_delivery_ledger_service(catalog, &name, None)?;
            catalog.audit(
                "api",
                "rollback-delivery-ledger-service",
                &name,
                format!(
                    "rolled back delivery ledger service from {} to {previous_image}; rolling voters together",
                    service.spec.image
                ),
            );
            result = json!({
                "deliveryLedgerService": name,
                "image": previous_image,
                "previousImage": service.spec.image,
                "changed": true,
                "steps": [
                    "restore the previous image",
                    "roll one voter at a time while the group stays quorate",
                    "verify /api Service and /ready on every voter"
                ],
            });
            Ok(())
        })
        .await?;
    Ok(Json(result))
}

async fn pause_delivery_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    set_delivery_ledger_paused(store, name, true).await
}

async fn resume_delivery_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    set_delivery_ledger_paused(store, name, false).await
}

async fn set_delivery_ledger_paused(
    store: Arc<Store>,
    name: String,
    paused: bool,
) -> Result<Json<Value>, ApiError> {
    let action = if paused {
        "pause-delivery-ledger-service"
    } else {
        "resume-delivery-ledger-service"
    };
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let service = catalog
                .delivery_ledger_services
                .get(&name)
                .cloned()
                .ok_or_else(|| {
                    ApiError::not_found(
                        "delivery_ledger_service_not_found",
                        format!("unknown delivery ledger service {name}"),
                    )
                })?;
            if service.spec.paused == paused {
                catalog.audit(
                    "api",
                    action,
                    &name,
                    format!(
                        "unchanged; delivery ledger service {name} is already {}",
                        if paused { "paused" } else { "running" }
                    ),
                );
                result = json!({
                    "deliveryLedgerService": name,
                    "paused": paused,
                    "changed": false,
                    "notes": [if paused {
                        "the delivery ledger service is already paused"
                    } else {
                        "the delivery ledger service is already running"
                    }],
                });
                return Ok(());
            }
            if let Some(target) = catalog.delivery_ledger_services.get_mut(&name) {
                target.spec.paused = paused;
                target.status.phase = crate::model::Phase::Pending;
                target.status.message = if paused {
                    "paused; operator scales the delivery voters and worker supervisor to zero"
                } else {
                    "resumed; operator restores the delivery voters and worker supervisor"
                }
                .to_string();
                target.status.conditions.clear();
            }
            render_delivery_ledger_service(catalog, &name, None)?;
            catalog.audit(
                "api",
                action,
                &name,
                format!(
                    "{} delivery ledger service {name} ({} voters, {} contracts)",
                    if paused { "paused" } else { "resumed" },
                    service.spec.replicas,
                    service.spec.contracts.len()
                ),
            );
            result = json!({
                "deliveryLedgerService": name,
                "paused": paused,
                "changed": true,
                "notes": [if paused {
                    "the operator scales the delivery voters and worker supervisor to zero; existing state stays on the PVCs"
                } else {
                    "the operator restores the configured delivery voters and workers; wait for DeliveryLedgerService.status.phase=Ready"
                }],
            });
            Ok(())
        })
        .await?;
    Ok(Json(result))
}

async fn option_ledger_services(
    State(store): State<Arc<Store>>,
    Query(query): Query<ListQuery>,
) -> Json<Value> {
    let catalog = store.snapshot();
    let labels = catalog.symbol_labels();
    let tokens = search_tokens(&query);
    let mut groups: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut items = Vec::new();
    for service in catalog.option_ledger_services.values() {
        let phase = if service.spec.paused {
            "Paused".to_string()
        } else {
            format!("{:?}", service.status.phase)
        };
        let state = if service.spec.paused {
            "paused"
        } else {
            "active"
        };
        if !optional_filter_matches(&query.phase, &phase)
            || !optional_filter_matches(&query.state, state)
        {
            continue;
        }
        let contract_names: Vec<String> = service
            .spec
            .contracts
            .iter()
            .map(|contract| {
                format!(
                    "{} {}",
                    contract.series,
                    labels.get(&contract.series).cloned().unwrap_or_default()
                )
            })
            .collect();
        let haystack = format!(
            "{} {} {} {} {} {}",
            service.name,
            service.spec.cell,
            service.spec.image,
            service.spec.spot_ledger,
            service.spec.instance_prefix,
            contract_names.join(" ")
        );
        if !matches_tokens(&tokens, &haystack) {
            continue;
        }
        count_group(&mut groups, "phase", &phase);
        count_group(&mut groups, "state", state);
        items.push(serde_json::to_value(service).unwrap_or(Value::Null));
    }
    Json(paged_list(items, &query, groups))
}

/// Server-side contract explorer for one options ledger cell: search/filter
/// by expiry or lifecycle phase, with per-expiry group counts and paging.
async fn option_ledger_service_contracts(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let service = catalog.option_ledger_services.get(&name).ok_or_else(|| {
        ApiError::not_found(
            "option_ledger_service_not_found",
            format!("unknown option ledger service {name}"),
        )
    })?;
    let labels = catalog.symbol_labels();
    let tokens = search_tokens(&query);
    let mut rows: Vec<(u64, u32, String, Value)> = Vec::new();
    let mut groups: BTreeMap<String, (u64, u32, BTreeMap<String, usize>, String)> = BTreeMap::new();
    for contract in &service.spec.contracts {
        let listing = service
            .status
            .listings
            .iter()
            .find(|listing| listing.series == contract.series);
        let label = labels
            .get(&contract.series)
            .cloned()
            .unwrap_or_else(|| contract.series.clone());
        let phase = listing
            .map(|listing| format!("{:?}", listing.phase))
            .unwrap_or_else(|| "Pending".to_string());
        let series_expiry = catalog
            .option_series
            .get(&contract.series)
            .map(|series| series.spec.expiry.as_str())
            .unwrap_or("");
        let expiry_ts = listing
            .map(|listing| listing.expiry_ts)
            .filter(|value| *value > 0)
            .or_else(|| {
                catalog
                    .option_expiries
                    .get(series_expiry)
                    .map(|expiry| expiry.spec.expiry_ts)
            })
            .unwrap_or(0);
        let expiry_code = label.split('-').take(2).collect::<Vec<_>>().join("-");
        let expiry_key = if expiry_code.matches('-').count() == 1 {
            expiry_code
        } else if !series_expiry.is_empty() {
            series_expiry.to_string()
        } else {
            "unknown".to_string()
        };
        if let Some(filter) = query
            .expiry
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            && !expiry_key.eq_ignore_ascii_case(filter)
            && !series_expiry.eq_ignore_ascii_case(filter)
            && !expiry_key
                .to_ascii_lowercase()
                .contains(&filter.to_ascii_lowercase())
        {
            continue;
        }
        if !optional_filter_matches(&query.phase, &phase) {
            continue;
        }
        let haystack = format!(
            "{} {} {} {} {} {} {}",
            label,
            contract.series,
            contract.contract,
            contract.target,
            contract.engine_id,
            expiry_key,
            phase
        );
        if !matches_tokens(&tokens, &haystack) {
            continue;
        }
        let entry = groups
            .entry(expiry_key.clone())
            .or_insert_with(|| (expiry_ts, 0, BTreeMap::new(), expiry_key.clone()));
        entry.0 = entry
            .0
            .min(if expiry_ts == 0 { u64::MAX } else { expiry_ts });
        entry.1 += 1;
        *entry.2.entry(phase.clone()).or_default() += 1;
        rows.push((
            expiry_ts,
            contract.contract,
            expiry_key.clone(),
            json!({
                "contract": contract.contract,
                "target": contract.target,
                "series": contract.series,
                "label": label,
                "engineId": contract.engine_id,
                "expiry": expiry_key,
                "expiryTs": expiry_ts,
                "phase": phase,
                "message": listing.map(|listing| listing.message.clone()).unwrap_or_default(),
            }),
        ));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let items: Vec<Value> = rows.into_iter().map(|(_, _, _, row)| row).collect();
    let total = items.len();
    let limit = list_limit(&query);
    let offset = list_offset(&query, limit).min(total);
    let page_items: Vec<Value> = items.into_iter().skip(offset).take(limit).collect();
    let has_more = offset + page_items.len() < total;
    let mut group_values: Vec<Value> = groups
        .into_values()
        .map(|(expiry_ts, count, phases, key)| {
            json!({
                "key": key,
                "expiry": key,
                "expiryTs": if expiry_ts == u64::MAX { 0 } else { expiry_ts },
                "count": count,
                "phases": phases,
            })
        })
        .collect();
    group_values.sort_by_key(|group| group["expiryTs"].as_u64().unwrap_or(0));
    Ok(Json(json!({
        "service": service.name,
        "items": page_items,
        "total": total,
        "offset": offset,
        "limit": limit,
        "hasMore": has_more,
        "nextOffset": has_more.then_some(offset + limit),
        "groups": group_values,
        "chain": service.status.chain,
        "conditions": service.status.conditions,
    })))
}

/// Global search palette endpoint. Returns grouped, bounded hits across every
/// resource family plus recent audit entries; each hit carries the view and
/// optional shard to navigate to in the console.
async fn global_search(
    State(store): State<Arc<Store>>,
    Query(query): Query<ListQuery>,
) -> Json<Value> {
    let catalog = store.snapshot();
    let labels = catalog.symbol_labels();
    let tokens = search_tokens(&query);
    let limit = query.limit.unwrap_or(10).clamp(1, 50);
    let mut groups: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut push_hit = |kind: &str,
                        name: &str,
                        title: String,
                        subtitle: String,
                        view: &str,
                        shard: Option<String>,
                        href: Option<String>| {
        let entries = groups.entry(kind.to_string()).or_default();
        if entries.len() >= limit {
            return;
        }
        entries.push(json!({
            "kind": kind,
            "name": name,
            "title": title,
            "subtitle": subtitle,
            "view": view,
            "shard": shard,
            "href": href,
        }));
    };
    for shard in catalog.shards.values() {
        let haystack = format!(
            "{} {} {:?} {}",
            shard.name, shard.spec.cell, shard.spec.class, shard.spec.image
        );
        if matches_tokens(&tokens, &haystack) {
            push_hit(
                "shard",
                &shard.name,
                shard.name.clone(),
                format!("shard · {} · {:?}", shard.spec.cell, shard.status.phase),
                "engine",
                Some(shard.name.clone()),
                None,
            );
        }
    }
    for symbol in catalog.symbols.values() {
        let label = labels.get(&symbol.name).cloned().unwrap_or_default();
        let deployment = catalog
            .deployments
            .values()
            .find(|deployment| deployment.spec.symbol_ref == symbol.name);
        let shard = deployment.map(|deployment| deployment.spec.shard_ref.clone());
        let haystack = format!(
            "{} {} {} {}",
            symbol.name,
            label,
            shard.clone().unwrap_or_default(),
            deployment
                .map(|deployment| format!("{:?}", deployment.spec.desired_state))
                .unwrap_or_default()
        );
        if matches_tokens(&tokens, &haystack) {
            push_hit(
                "symbol",
                &symbol.name,
                if label.is_empty() {
                    symbol.name.clone()
                } else {
                    label
                },
                format!(
                    "symbol · {}{}",
                    symbol.name,
                    shard
                        .as_deref()
                        .map(|shard| format!(" · shard {shard}"))
                        .unwrap_or_default()
                ),
                "engine",
                shard,
                None,
            );
        }
    }
    for service in catalog.market_data_services.values() {
        let haystack = format!(
            "{} {} {} {}",
            service.name,
            service.spec.cell,
            service.spec.image,
            service.spec.symbols.join(" ")
        );
        if matches_tokens(&tokens, &haystack) {
            push_hit(
                "marketData",
                &service.name,
                service.name.clone(),
                format!(
                    "market data · {} · {:?}",
                    service.spec.cell, service.status.phase
                ),
                "marketdata",
                None,
                None,
            );
        }
    }
    for system in catalog.order_systems.values() {
        let targets = system
            .spec
            .targets
            .iter()
            .map(|target| format!("{} {}", target.symbol, target.label))
            .collect::<Vec<_>>()
            .join(" ");
        let haystack = format!(
            "{} {} {} {}",
            system.name, system.spec.cell, system.spec.image, targets
        );
        if matches_tokens(&tokens, &haystack) {
            push_hit(
                "orderSystem",
                &system.name,
                system.name.clone(),
                format!(
                    "order system · {} · {:?}",
                    system.spec.cell, system.status.phase
                ),
                "ordersystem",
                None,
                None,
            );
        }
    }
    for service in catalog.ledger_services.values() {
        let haystack = format!(
            "{} {} {} {}",
            service.name, service.spec.cell, service.spec.image, service.spec.instance_prefix
        );
        if matches_tokens(&tokens, &haystack) {
            push_hit(
                "ledger",
                &service.name,
                service.name.clone(),
                format!(
                    "spot ledger · {} · {:?}",
                    service.spec.cell, service.status.phase
                ),
                "ledger",
                None,
                None,
            );
        }
    }
    for service in catalog.perp_ledger_services.values() {
        let markets = service
            .spec
            .markets
            .iter()
            .map(|market| market.symbol.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let haystack = format!(
            "{} {} {} {}",
            service.name, service.spec.cell, service.spec.image, markets
        );
        if matches_tokens(&tokens, &haystack) {
            push_hit(
                "perp",
                &service.name,
                service.name.clone(),
                format!(
                    "perp ledger · {} · {:?}",
                    service.spec.cell, service.status.phase
                ),
                "perp",
                None,
                None,
            );
        }
    }
    for service in catalog.delivery_ledger_services.values() {
        let contracts = service
            .spec
            .contracts
            .iter()
            .map(|contract| {
                format!(
                    "{} {} {} {}",
                    contract.symbol,
                    contract.display_alias.as_deref().unwrap_or_default(),
                    labels.get(&contract.symbol).cloned().unwrap_or_default(),
                    contract.status.as_str()
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        let haystack = format!(
            "{} {} {} {} {} {}",
            service.name,
            service.spec.cell,
            service.spec.image,
            service.spec.asset,
            service.spec.spot_ledger,
            contracts
        );
        if matches_tokens(&tokens, &haystack) {
            push_hit(
                "delivery",
                &service.name,
                service.name.clone(),
                format!(
                    "delivery futures · {} · {:?}",
                    service.spec.cell, service.status.phase
                ),
                "delivery",
                None,
                None,
            );
        }
    }
    for service in catalog.option_ledger_services.values() {
        let contracts = service
            .spec
            .contracts
            .iter()
            .map(|contract| {
                format!(
                    "{} {}",
                    contract.series,
                    labels.get(&contract.series).cloned().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        let haystack = format!(
            "{} {} {} {}",
            service.name, service.spec.cell, service.spec.image, contracts
        );
        if matches_tokens(&tokens, &haystack) {
            push_hit(
                "optionLedger",
                &service.name,
                service.name.clone(),
                format!(
                    "options ledger · {} · {:?}",
                    service.spec.cell, service.status.phase
                ),
                "options",
                None,
                None,
            );
        }
    }
    for terminal in catalog.trading_terminals.values() {
        let haystack = format!(
            "{} {} {} {}",
            terminal.name, terminal.spec.cell, terminal.spec.image, terminal.spec.ingress
        );
        if matches_tokens(&tokens, &haystack) {
            push_hit(
                "tradingTerminal",
                &terminal.name,
                terminal.name.clone(),
                format!(
                    "trading terminal · {} · {:?}",
                    terminal.spec.cell, terminal.status.phase
                ),
                "tradingterminal",
                None,
                None,
            );
        }
    }
    for entry in catalog.audit_newest_first().into_iter().take(500) {
        let haystack = format!(
            "{} {} {} {} {}",
            entry.actor, entry.action, entry.target, entry.detail, entry.request_id
        );
        if matches_tokens(&tokens, &haystack) {
            push_hit(
                "audit",
                &entry.target,
                format!("{} · {}", entry.action, entry.target),
                format!("audit · {} · {}", entry.actor, entry.detail),
                "audit",
                None,
                None,
            );
        }
    }
    let total: usize = groups.values().map(Vec::len).sum();
    let hits: Vec<Value> = groups.values().flatten().cloned().collect();
    Json(json!({
        "q": query.q.unwrap_or_default(),
        "total": total,
        "groups": groups,
        "hits": hits,
    }))
}

#[derive(Debug, Deserialize)]
struct OptionPlanQuery {
    /// Override the planner clock (epoch milliseconds); useful for previews.
    #[serde(rename = "nowMs")]
    now_ms: Option<u64>,
    /// Override the strike anchor (a decimal price).
    anchor: Option<String>,
    /// Override `listing.underlying`.
    underlying: Option<String>,
}

/// Read-only daily-chain preview. It renders the same plan the operator will
/// apply in D1, without creating or updating any catalog object.
async fn option_ledger_service_plan(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Query(query): Query<OptionPlanQuery>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let service = catalog.option_ledger_services.get(&name).ok_or_else(|| {
        ApiError::not_found(
            "option_ledger_service_not_found",
            format!("unknown option ledger service {name}"),
        )
    })?;
    let Some(listing) = service.spec.listing.as_ref() else {
        return Err(ApiError::bad_request(
            "listing_disabled",
            "spec.listing is not configured for this option ledger service",
        ));
    };
    if !listing.enabled {
        return Err(ApiError::bad_request(
            "listing_disabled",
            "spec.listing.enabled is false",
        ));
    }
    let underlying = query
        .underlying
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(&listing.underlying);
    let existing_series: BTreeSet<String> = catalog.option_series.keys().cloned().collect();
    let template_shard_name = listing.placement.template_shard_name();
    let template = crate::options_chain::resolve_template_shard(&catalog, service);
    let shard = template.as_ref();
    let shard_missing = shard.is_none();
    // A per-expiry plan has one shard per date, so the single template's
    // capacity/slot set cannot describe the result. The operator validates
    // each generated shard when it materializes the plan.
    let per_expiry = listing.placement.shard_per_expiry;
    let shard_capacity = if per_expiry {
        None
    } else {
        shard.map(|shard| u32::from(shard.spec.packing.max_processes_per_pod))
    };
    let http_base_port = if per_expiry {
        None
    } else {
        shard.map(|shard| shard.spec.network.http_base_port)
    };
    let existing_slots: Vec<(u16, String)> = if per_expiry {
        Vec::new()
    } else {
        catalog
            .deployments
            .values()
            .filter(|deployment| {
                deployment.spec.shard_ref == template_shard_name
                    && deployment.spec.desired_state != DeploymentState::Disabled
            })
            .map(|deployment| {
                (
                    deployment.spec.placement.slot,
                    deployment.spec.symbol_ref.clone(),
                )
            })
            .collect()
    };
    let now_ms = query
        .now_ms
        .unwrap_or_else(|| now_epoch().saturating_mul(1_000));
    let mut plan = options_plan::plan_chain(
        listing,
        &options_plan::PlanContext {
            now_ms,
            underlying,
            anchor: query.anchor.as_deref(),
            bindings: &service.spec.contracts,
            existing_series: &existing_series,
            shard_capacity,
            http_base_port,
            existing_slots: &existing_slots,
        },
    );
    if !template_shard_name.trim().is_empty() && shard_missing {
        plan.conflicts.push(options_plan::PlanConflict {
            code: "shard_missing".to_string(),
            message: format!("placement shard {template_shard_name} is not in the catalog"),
        });
    }
    Ok(Json(json!(plan)))
}

fn validate_option_ledger_service_spec(service: &OptionLedgerService) -> Result<(), ApiError> {
    if service.name.trim().is_empty() {
        return Err(ApiError::bad_request(
            "invalid_name",
            "option-ledger-service name is required",
        ));
    }
    if service.spec.cell.trim().is_empty() {
        return Err(ApiError::bad_request(
            "cell_required",
            "spec.cell is required",
        ));
    }
    if service.spec.image.trim().is_empty() {
        return Err(ApiError::bad_request(
            "image_required",
            "spec.image is required",
        ));
    }
    if service.spec.image.chars().any(char::is_whitespace) {
        return Err(ApiError::bad_request(
            "invalid_image",
            "spec.image must be one image reference without whitespace",
        ));
    }
    if service.spec.replicas == 0
        || service.spec.replicas.is_multiple_of(2)
        || service.spec.replicas > 9
    {
        return Err(ApiError::bad_request(
            "invalid_replicas",
            "spec.replicas must be an odd number from 1 to 9",
        ));
    }
    if service.spec.api_port < 1024 || u32::from(service.spec.api_port) + 2 > u32::from(u16::MAX) {
        return Err(ApiError::bad_request(
            "invalid_port",
            "spec.apiPort must leave room for the raft and status ports",
        ));
    }
    if service.spec.instance_prefix.trim().is_empty() {
        return Err(ApiError::bad_request(
            "invalid_instance_prefix",
            "spec.instancePrefix is required",
        ));
    }
    if service.spec.storage.size.trim().is_empty() {
        return Err(ApiError::bad_request(
            "storage_required",
            "spec.storage.size is required",
        ));
    }
    if service.spec.spot_ledger.trim().is_empty() {
        return Err(ApiError::bad_request(
            "spot_ledger_required",
            "spec.spotLedger is required",
        ));
    }
    let listing_enabled = service
        .spec
        .listing
        .as_ref()
        .is_some_and(|listing| listing.enabled);
    if service.spec.contracts.is_empty() && !listing_enabled {
        return Err(ApiError::bad_request(
            "contracts_required",
            "declare at least one option contract (or enable spec.listing)",
        ));
    }
    if let Some(listing) = service.spec.listing.as_ref().filter(|_| listing_enabled) {
        if listing.underlying.trim().is_empty() {
            return Err(ApiError::bad_request(
                "listing_underlying_required",
                "spec.listing.underlying is required when the planner is enabled",
            ));
        }
        if listing.placement.first_contract_id == 0 {
            return Err(ApiError::bad_request(
                "listing_first_contract_id_required",
                "spec.listing.placement.firstContractId must be nonzero",
            ));
        }
        if listing.placement.shard.trim().is_empty() {
            return Err(ApiError::bad_request(
                "listing_shard_required",
                "spec.listing.placement.shard is required when the planner is enabled",
            ));
        }
        if !listing.placement.shard_memory_request.trim().is_empty()
            && crate::validate::parse_memory_bytes(&listing.placement.shard_memory_request).is_err()
        {
            return Err(ApiError::bad_request(
                "invalid_shard_memory_request",
                "spec.listing.placement.shardMemoryRequest must be a Kubernetes memory quantity",
            ));
        }
    }
    if service.spec.workers.page_limit == 0 || service.spec.workers.page_limit > 128 {
        return Err(ApiError::bad_request(
            "invalid_page_limit",
            "spec.workers.pageLimit must be 1..=128",
        ));
    }
    if service.spec.workers.poll_ms > 60_000
        || !(50..=60_000).contains(&service.spec.workers.risk_interval_ms)
        || service.spec.workers.risk_max_decisions == 0
        || service.spec.workers.contracts_per_worker > 4_096
        || !(1..=64).contains(&service.spec.workers.rollout_batch)
    {
        return Err(ApiError::bad_request(
            "invalid_workers",
            "worker poll/risk/rollout bounds are invalid",
        ));
    }
    Ok(())
}

async fn create_option_ledger_service(
    State(store): State<Arc<Store>>,
    Json(mut service): Json<OptionLedgerService>,
) -> Result<Json<Value>, ApiError> {
    service.name = service.name.trim().to_string();
    validate_option_ledger_service_spec(&service)?;
    let name = service.name.clone();
    store
        .mutate(|catalog| {
            if !catalog.cells.contains_key(&service.spec.cell) {
                return Err(ApiError::bad_request(
                    "unknown_cell",
                    format!("cell {} is not in the catalog", service.spec.cell),
                ));
            }
            if service.namespace.is_empty() {
                service.namespace = catalog
                    .cells
                    .get(&service.spec.cell)
                    .map(|cell| cell.namespace.clone())
                    .unwrap_or_default();
            }
            if catalog.option_ledger_services.contains_key(&name) {
                return Err(ApiError::bad_request(
                    "duplicate_name",
                    format!("option ledger service {name} already exists"),
                ));
            }
            catalog
                .option_ledger_services
                .insert(name.clone(), service.clone());
            render_option_ledger_service(catalog, &name, None)?;
            catalog.audit(
                "api",
                "create-option-ledger-service",
                &name,
                format!(
                    "created option ledger service in cell {} ({} voters, api port {}, {} contracts)",
                    service.spec.cell,
                    service.spec.replicas,
                    service.spec.api_port,
                    service.spec.contracts.len()
                ),
            );
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "optionLedgerService": service })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloseOptionChainRequest {
    /// Typed confirmation: the path date/expiry or normalized `YYMMDD`.
    #[serde(default)]
    confirm: String,
    /// Optional explicit underlying settlement price for the administrative
    /// close; omitted uses the contract fallback or the ledger's fresh
    /// replicated risk checkpoint.
    #[serde(default)]
    settlement_price: Option<String>,
}

/// Administratively close one options chain date. The manager removes the
/// date's ledger bindings and disables its deployments/routes; the operator
/// drains workers and engine children, then deletes the generated CRs and the
/// per-date shard. Ledger history is retained.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloseDeliveryContractRequest {
    /// Typed confirmation: the contract id or its trading symbol.
    #[serde(default)]
    confirm: String,
    /// Optional explicit settlement price for the administrative close;
    /// omitted prefers a fresh mark view or the ledger's checkpoint.
    #[serde(default)]
    settlement_price: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

/// Administratively close one delivery contract. The manager stages
/// `adminClose`/`adminClosePrice` and records the contract in
/// `spec.retiredContracts`; the expiry worker atomically expires working
/// orders/conditionals, settles open positions and releases holds/margin.
/// The operator drains workers/targets/registrations/engine children after
/// the ledger reports `Delisted`, then removes the generated resources while
/// keeping ledger/history intact.
async fn close_delivery_contract(
    State(store): State<Arc<Store>>,
    Path((name, contract)): Path<(String, String)>,
    Json(request): Json<CloseDeliveryContractRequest>,
) -> Result<Json<Value>, ApiError> {
    let contract_id = contract.trim().parse::<u32>().map_err(|_| {
        ApiError::bad_request(
            "invalid_delivery_contract",
            format!("delivery contract {contract:?} is not a positive integer"),
        )
    })?;
    let mut closed = None;
    store
        .mutate(|catalog| {
            closed = Some(provision::close_delivery_contract(
                catalog,
                &name,
                contract_id,
                &request.confirm,
                request.settlement_price.as_deref().unwrap_or(""),
                request.reason.as_deref().unwrap_or(""),
            )?);
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "close": closed })))
}

async fn close_option_chain_date(
    State(store): State<Arc<Store>>,
    Path((name, date)): Path<(String, String)>,
    Json(request): Json<CloseOptionChainRequest>,
) -> Result<Json<Value>, ApiError> {
    let mut closed = None;
    store
        .mutate(|catalog| {
            closed = Some(provision::close_option_chain_date(
                catalog,
                &name,
                &date,
                &request.confirm,
                request.settlement_price.as_deref().unwrap_or(""),
            )?);
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "close": closed })))
}

async fn update_option_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(mut service): Json<OptionLedgerService>,
) -> Result<Json<Value>, ApiError> {
    service.name = name.clone();
    validate_option_ledger_service_spec(&service)?;
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let existing = catalog
                .option_ledger_services
                .get(&name)
                .cloned()
                .ok_or_else(|| {
                    ApiError::not_found(
                        "option_ledger_service_not_found",
                        format!("unknown option ledger service {name}"),
                    )
                })?;
            if service.namespace.is_empty() {
                service.namespace = existing.namespace.clone();
            }
            let mut next = service.clone();
            next.status = existing.status.clone();
            catalog
                .option_ledger_services
                .insert(name.clone(), next.clone());
            render_option_ledger_service(catalog, &name, None)?;
            next.status.phase = crate::model::Phase::Pending;
            next.status.message =
                "configuration updated; operator reconciling the options cell".to_string();
            catalog
                .option_ledger_services
                .insert(name.clone(), next.clone());
            catalog.audit(
                "api",
                "update-option-ledger-service",
                &name,
                format!(
                    "updated option ledger config in cell {} ({} voters, {} contracts); phase Pending",
                    next.spec.cell,
                    next.spec.replicas,
                    next.spec.contracts.len()
                ),
            );
            result = json!({ "optionLedgerService": next });
            Ok(())
        })
        .await?;
    Ok(Json(result))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteOptionLedgerQuery {
    #[serde(default)]
    confirm: Option<String>,
    #[serde(default, alias = "acknowledge_backup")]
    acknowledge_backup: Option<bool>,
}

fn normalized_api_address(address: &str) -> String {
    let trimmed = address.trim();
    let without_scheme = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or(trimmed);
    without_scheme
        .trim_end_matches('/')
        .split('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn option_ledger_matches_address(
    address: &str,
    name: &str,
    namespace: &str,
    api_port: u16,
) -> bool {
    let normalized = normalized_api_address(address);
    if normalized.is_empty() {
        return false;
    }
    let namespace = if namespace.is_empty() {
        crate::crd::DEFAULT_NAMESPACE
    } else {
        namespace
    };
    let name = name.to_ascii_lowercase();
    let namespace = namespace.to_ascii_lowercase();
    let candidates = [
        format!("{name}:{api_port}"),
        format!("{name}.{namespace}:{api_port}"),
        format!("{name}.{namespace}.svc:{api_port}"),
        format!("{name}.{namespace}.svc.cluster.local:{api_port}"),
    ];
    candidates
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(&normalized))
}

fn order_systems_referencing_option_ledger(
    catalog: &Catalog,
    service: &OptionLedgerService,
) -> Vec<String> {
    let mut names: Vec<String> = catalog
        .order_systems
        .values()
        .filter(|system| {
            system.spec.targets.iter().any(|target| {
                target.product == crate::model::OrderSystemProduct::Options
                    && target
                        .options_ledger_addr
                        .as_deref()
                        .is_some_and(|address| {
                            option_ledger_matches_address(
                                address,
                                &service.name,
                                &service.namespace,
                                service.spec.api_port,
                            )
                        })
            })
        })
        .map(|system| system.name.clone())
        .collect();
    names.sort();
    names.dedup();
    names
}

fn option_ledger_delete_not_paused(name: &str) -> ApiError {
    ApiError::conflict(
        "option_ledger_not_paused",
        format!(
            "option ledger service {name} is active; pause it with POST /api/v1/option-ledger-services/{name}/pause before deleting"
        ),
    )
}

fn option_ledger_delete_referenced(name: &str, references: &[String]) -> ApiError {
    ApiError::conflict(
        "option_ledger_referenced",
        format!(
            "option ledger service {name} is referenced by order system(s): {}; remove those options targets before deleting",
            references.join(", ")
        ),
    )
}

async fn delete_option_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Query(query): Query<DeleteOptionLedgerQuery>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let header_confirm = headers
        .get("x-confirm-name")
        .and_then(|value| value.to_str().ok())
        .map(str::trim);
    let confirmed = query.confirm.as_deref().map(str::trim) == Some(name.as_str())
        || header_confirm == Some(name.as_str());
    if !confirmed {
        return Err(ApiError::bad_request(
            "confirmation_required",
            format!(
                "deleting option ledger service {name} requires typed confirmation (?confirm={name} or X-Confirm-Name: {name})"
            ),
        ));
    }
    let snapshot = store.snapshot();
    let service = snapshot
        .option_ledger_services
        .get(&name)
        .cloned()
        .ok_or_else(|| {
            ApiError::not_found(
                "option_ledger_service_not_found",
                format!("unknown option ledger service {name}"),
            )
        })?;
    if !service.spec.paused {
        return Err(option_ledger_delete_not_paused(&name));
    }
    let references = order_systems_referencing_option_ledger(&snapshot, &service);
    if !references.is_empty() {
        return Err(option_ledger_delete_referenced(&name, &references));
    }
    let acknowledged = query.acknowledge_backup.unwrap_or(false);
    let mut backup_verified = false;
    if !acknowledged {
        backup_verified = match store.backup_status(&name).await {
            Ok(Some(record)) => backup::view_backup_status(&name, Some(&record), now_epoch()).ok,
            _ => false,
        };
        if !backup_verified {
            return Err(ApiError::conflict(
                "backup_required",
                format!(
                    "option ledger service {name} has no fresh verified backup status; create a backup or repeat with ?acknowledgeBackup=true"
                ),
            ));
        }
    }
    store
        .mutate(|catalog| {
            let removed = catalog
                .option_ledger_services
                .get(&name)
                .cloned()
                .ok_or_else(|| {
                    ApiError::not_found(
                        "option_ledger_service_not_found",
                        format!("unknown option ledger service {name}"),
                    )
                })?;
            if !removed.spec.paused {
                return Err(option_ledger_delete_not_paused(&name));
            }
            let references = order_systems_referencing_option_ledger(catalog, &removed);
            if !references.is_empty() {
                return Err(option_ledger_delete_referenced(&name, &references));
            }
            catalog.option_ledger_services.remove(&name);
            let backup_state = if backup_verified {
                "verified fresh backup"
            } else {
                "operator acknowledged backup/data-loss risk"
            };
            catalog.audit(
                "api",
                "delete-option-ledger-service",
                &name,
                format!(
                    "deleted paused option ledger service in cell {} ({} voters, {} contracts); {backup_state}; operator prunes workloads",
                    removed.spec.cell,
                    removed.spec.replicas,
                    removed.spec.contracts.len()
                ),
            );
            Ok(())
        })
        .await?;
    Ok(Json(json!({
        "deleted": name,
        "backupAcknowledged": acknowledged,
        "backupVerified": backup_verified
    })))
}

async fn pause_option_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    set_option_ledger_paused(store, name, true).await
}

async fn resume_option_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    set_option_ledger_paused(store, name, false).await
}

async fn set_option_ledger_paused(
    store: Arc<Store>,
    name: String,
    paused: bool,
) -> Result<Json<Value>, ApiError> {
    let action = if paused {
        "pause-option-ledger-service"
    } else {
        "resume-option-ledger-service"
    };
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let service = catalog
                .option_ledger_services
                .get(&name)
                .cloned()
                .ok_or_else(|| {
                    ApiError::not_found(
                        "option_ledger_service_not_found",
                        format!("unknown option ledger service {name}"),
                    )
                })?;
            if service.spec.paused == paused {
                catalog.audit(
                    "api",
                    action,
                    &name,
                    format!(
                        "unchanged; option ledger service {name} is already {}",
                        if paused { "paused" } else { "running" }
                    ),
                );
                result = json!({
                    "optionLedgerService": name,
                    "paused": paused,
                    "changed": false,
                    "notes": [if paused {
                        "the option ledger service is already paused"
                    } else {
                        "the option ledger service is already running"
                    }],
                });
                return Ok(());
            }
            if let Some(target) = catalog.option_ledger_services.get_mut(&name) {
                target.spec.paused = paused;
                target.status.phase = crate::model::Phase::Pending;
                target.status.message = if paused {
                    "paused; operator scales the options voters and workers to zero"
                } else {
                    "resumed; operator restoring the options voters and workers"
                }
                .to_string();
                target.status.conditions.clear();
            }
            render_option_ledger_service(catalog, &name, None)?;
            catalog.audit(
                "api",
                action,
                &name,
                format!(
                    "{} option ledger service {name} ({} voters, {} contracts)",
                    if paused { "paused" } else { "resumed" },
                    service.spec.replicas,
                    service.spec.contracts.len()
                ),
            );
            result = json!({
                "optionLedgerService": name,
                "paused": paused,
                "changed": true,
                "notes": [if paused {
                    "the operator scales the options voters and workers to zero; existing holds and state stay on the PVCs"
                } else {
                    "the operator restores the configured options voters and workers; wait for OptionLedgerService.status.phase=Ready"
                }],
            });
            Ok(())
        })
        .await?;
    Ok(Json(result))
}

async fn option_ledger_service_detail(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let service = catalog.option_ledger_services.get(&name).ok_or_else(|| {
        ApiError::not_found(
            "option_ledger_service_not_found",
            format!("unknown option ledger service {name}"),
        )
    })?;
    let report = validate_catalog(&catalog);
    let mut scope = BTreeSet::new();
    scope.insert(name.clone());
    let api = format!(
        "{}.{}.svc.cluster.local:{}",
        dns_label(&service.name),
        service.namespace,
        service.spec.api_port
    );
    let raft = format!(
        "{}-headless.{}.svc.cluster.local:{}",
        dns_label(&service.name),
        service.namespace,
        service.spec.api_port.saturating_add(1)
    );
    let status = format!(
        "{}-headless.{}.svc.cluster.local:{}",
        dns_label(&service.name),
        service.namespace,
        service.spec.api_port.saturating_add(2)
    );
    let spot = catalog
        .ledger_services
        .get(&service.spec.spot_ledger)
        .map(|spot| {
            format!(
                "{}.{}.svc.cluster.local:{}",
                dns_label(&spot.name),
                spot.namespace,
                spot.spec.api_port
            )
        });
    let contracts: Vec<Value> = service
        .spec
        .contracts
        .iter()
        .map(|contract| {
            let series = catalog.option_series.get(&contract.series);
            json!({
                "contract": contract.contract,
                "target": contract.target,
                "engineId": contract.engine_id,
                "series": contract.series,
                "strike": series.map(|series| series.spec.strike.clone()),
                "right": series.map(|series| series.spec.right.clone()),
            })
        })
        .collect();
    Ok(Json(json!({
        "optionLedgerService": service,
        "resourceVersion": store.object_resource_version(CrdKind::OptionLedgerService, &service.namespace, &name),
        "urls": {
            "api": api,
            "raft": raft,
            "status": status,
            "spotLedger": spot,
            "console": format!("/api/v1/option-ledger-services/{name}/console/"),
        },
        "contracts": contracts,
        "validation": report.scoped(&scope),
    })))
}

async fn option_ledger_service_manifests(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let objects = render_option_ledger_service(&catalog, &name, None)?;
    let mut list = as_list(objects);
    list["metadata"] = json!({
        "name": format!("{name}-manifests"),
        "annotations": { "matching.io/rendered-by": "k8s_control_plane" },
    });
    Ok(Json(list))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScaleOptionLedgerServiceRequest {
    replicas: u16,
}

async fn scale_option_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(request): Json<ScaleOptionLedgerServiceRequest>,
) -> Result<Json<Value>, ApiError> {
    if request.replicas == 0 || request.replicas.is_multiple_of(2) || request.replicas > 9 {
        return Err(ApiError::bad_request(
            "invalid_replicas",
            "replicas must be an odd number from 1 to 9",
        ));
    }
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let service = catalog
                .option_ledger_services
                .get_mut(&name)
                .ok_or_else(|| {
                    ApiError::not_found(
                        "option_ledger_service_not_found",
                        format!("unknown option ledger service {name}"),
                    )
                })?;
            if service.spec.paused {
                return Err(ApiError::conflict(
                    "option_ledger_service_paused",
                    format!("option ledger service {name} is paused; resume it before scaling"),
                ));
            }
            let previous = service.spec.replicas;
            service.spec.replicas = request.replicas;
            service.status.phase = crate::model::Phase::Pending;
            service.status.message =
                "replica update requested; use AddLearner/ChangeMembership for a live change"
                    .to_string();
            catalog.audit(
                "api",
                "scale-option-ledger-service",
                &name,
                format!(
                    "scaled option ledger service from {previous} to {} voters; membership changes use AddLearner/ChangeMembership",
                    request.replicas
                ),
            );
            result = json!({
                "optionLedgerService": name,
                "previousReplicas": previous,
                "replicas": request.replicas,
                "steps": [
                    "apply the desired StatefulSet replica count",
                    "add a learner and wait for catch-up before promoting it",
                    "transfer leadership away from a removed voter first"
                ],
            });
            Ok(())
        })
        .await?;
    Ok(Json(result))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpgradeOptionLedgerServiceRequest {
    image: String,
    #[serde(default)]
    release: Option<OptionLedgerRelease>,
}

async fn upgrade_option_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(request): Json<UpgradeOptionLedgerServiceRequest>,
) -> Result<Json<Value>, ApiError> {
    let image = request.image.trim().to_string();
    if image.is_empty() {
        return Err(ApiError::bad_request(
            "image_required",
            "target image must not be empty",
        ));
    }
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let service = catalog
                .option_ledger_services
                .get(&name)
                .cloned()
                .ok_or_else(|| {
                    ApiError::not_found(
                        "option_ledger_service_not_found",
                        format!("unknown option ledger service {name}"),
                    )
                })?;
            if service.spec.paused {
                return Err(ApiError::conflict(
                    "option_ledger_service_paused",
                    format!("option ledger service {name} is paused; resume it before upgrading"),
                ));
            }
            if let Some(release) = request.release
                && !service.spec.release.can_roll_to(&release)
            {
                return Err(ApiError::conflict(
                    "option_ledger_release_incompatible",
                    format!(
                        "wire/snapshot {}/{} cannot roll to {}/{}",
                        service.spec.release.wire_version,
                        service.spec.release.snapshot_version,
                        release.wire_version,
                        release.snapshot_version,
                    ),
                ));
            }
            if service.spec.image == image && request.release.is_none() {
                catalog.audit(
                    "api",
                    "upgrade-option-ledger-service",
                    &name,
                    format!("unchanged; option ledger service {name} already has image {image}"),
                );
                result = json!({
                    "optionLedgerService": name,
                    "image": image,
                    "changed": false,
                    "steps": [],
                    "notes": ["the option ledger service already has this image"],
                });
                return Ok(());
            }
            if let Some(target) = catalog.option_ledger_services.get_mut(&name) {
                target.status.previous_image = Some(service.spec.image.clone());
                target.status.previous_release = Some(service.spec.release);
                target.spec.image = image.clone();
                if let Some(release) = request.release {
                    target.spec.release = release;
                }
                target.status.phase = crate::model::Phase::Pending;
                target.status.message =
                    "image update requested; operator rolling the options voters".to_string();
                target.status.conditions.clear();
            }
            render_option_ledger_service(catalog, &name, None)?;
            catalog.audit(
                "api",
                "upgrade-option-ledger-service",
                &name,
                format!(
                    "{image} on option ledger service {name}; previous {}; rolling voters",
                    service.spec.image
                ),
            );
            result = json!({
                "optionLedgerService": name,
                "image": image,
                "previousImage": service.spec.image,
                "changed": true,
                "steps": [
                    "apply the new options-ledger image to the StatefulSet",
                    "delete one voter at a time and wait for readiness",
                    "verify /ready, the contract bootstrap and the risk policy"
                ],
            });
            Ok(())
        })
        .await?;
    Ok(Json(result))
}

async fn rollback_option_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let service = catalog
                .option_ledger_services
                .get(&name)
                .cloned()
                .ok_or_else(|| {
                    ApiError::not_found(
                        "option_ledger_service_not_found",
                        format!("unknown option ledger service {name}"),
                    )
                })?;
            if service.spec.paused {
                return Err(ApiError::conflict(
                    "option_ledger_service_paused",
                    format!(
                        "option ledger service {name} is paused; resume it before rolling back"
                    ),
                ));
            }
            let Some(previous_image) = service.status.previous_image.clone() else {
                return Err(ApiError::conflict(
                    "no_previous_image",
                    format!("option ledger service {name} has no previous image"),
                ));
            };
            let previous_release = service.status.previous_release;
            if let Some(target) = catalog.option_ledger_services.get_mut(&name) {
                target.status.previous_image = Some(service.spec.image.clone());
                target.status.previous_release = Some(service.spec.release);
                target.spec.image = previous_image.clone();
                if let Some(release) = previous_release {
                    target.spec.release = release;
                }
                target.status.phase = crate::model::Phase::Pending;
                target.status.message =
                    "rollback requested; operator rolling the options voters".to_string();
                target.status.conditions.clear();
            }
            render_option_ledger_service(catalog, &name, None)?;
            catalog.audit(
                "api",
                "rollback-option-ledger-service",
                &name,
                format!(
                    "rolled back option ledger service from {} to {previous_image}; rolling voters",
                    service.spec.image
                ),
            );
            result = json!({
                "optionLedgerService": name,
                "image": previous_image,
                "changed": true,
                "steps": ["restore the previous image/release", "roll one voter at a time"],
            });
            Ok(())
        })
        .await?;
    Ok(Json(result))
}

async fn trading_terminals(
    State(store): State<Arc<Store>>,
    Query(query): Query<ListQuery>,
) -> Json<Value> {
    let catalog = store.snapshot();
    let tokens = search_tokens(&query);
    let mut groups: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut items = Vec::new();
    for terminal in catalog.trading_terminals.values() {
        let phase = if terminal.spec.paused {
            "Paused".to_string()
        } else {
            format!("{:?}", terminal.status.phase)
        };
        let state = if terminal.spec.paused {
            "paused"
        } else {
            "active"
        };
        if !optional_filter_matches(&query.phase, &phase)
            || !optional_filter_matches(&query.state, state)
        {
            continue;
        }
        let haystack = format!(
            "{} {} {} {} {}",
            terminal.name,
            terminal.spec.cell,
            terminal.spec.image,
            terminal.spec.ingress,
            terminal.spec.md_upstream
        );
        if !matches_tokens(&tokens, &haystack) {
            continue;
        }
        count_group(&mut groups, "phase", &phase);
        count_group(&mut groups, "state", state);
        let mut value = serde_json::to_value(terminal).unwrap_or(Value::Null);
        let cell = catalog
            .cells
            .get(&terminal.spec.cell)
            .map(|cell| cell.name.as_str());
        value["service"] = Value::String(dns_label(&terminal.name));
        value["url"] = Value::String(trading_terminal_url(terminal, cell));
        value["upstreams"] = trading_terminal_upstreams(terminal);
        items.push(value);
    }
    Json(paged_list(items, &query, groups))
}

async fn create_trading_terminal(
    State(store): State<Arc<Store>>,
    Json(mut terminal): Json<TradingTerminal>,
) -> Result<Json<Value>, ApiError> {
    terminal.name = terminal.name.trim().to_string();
    if terminal.name.is_empty() {
        return Err(ApiError::bad_request(
            "invalid_name",
            "trading terminal name is required",
        ));
    }
    if terminal.spec.cell.trim().is_empty() {
        return Err(ApiError::bad_request(
            "cell_required",
            "spec.cell is required",
        ));
    }
    if terminal.spec.image.trim().is_empty() {
        return Err(ApiError::bad_request(
            "image_required",
            "spec.image is required",
        ));
    }
    let ingress = terminal
        .spec
        .ingress
        .trim()
        .trim_end_matches('.')
        .to_string();
    // An empty host is allowed: the renderer advertises `terminal.<cell>` as a default.
    if !ingress.is_empty()
        && (ingress.contains("://")
            || ingress.contains('/')
            || ingress.contains(char::is_whitespace)
            || !ingress.split('.').all(|label| !label.is_empty()))
    {
        return Err(ApiError::bad_request(
            "invalid_ingress",
            "spec.ingress must be a bare DNS host, not a URL or a path",
        ));
    }
    terminal.spec.ingress = ingress;
    let name = terminal.name.clone();
    store
        .mutate(|catalog| {
            if catalog.trading_terminals.contains_key(&name) {
                return Err(ApiError::bad_request(
                    "duplicate_name",
                    format!("trading terminal {name} already exists"),
                ));
            }
            let cell = catalog.cells.get(&terminal.spec.cell).ok_or_else(|| {
                ApiError::bad_request(
                    "unknown_cell",
                    format!("cell {} is not in the catalog", terminal.spec.cell),
                )
            })?;
            if terminal.namespace.is_empty() {
                terminal.namespace = cell.namespace.clone();
            }
            catalog
                .trading_terminals
                .insert(name.clone(), terminal.clone());
            let report = validate_catalog(catalog).scoped(&BTreeSet::from([name.clone()]));
            if !report.is_ok() {
                return Err(ApiError::unprocessable(report));
            }
            catalog.audit(
                "api",
                "create-trading-terminal",
                &name,
                format!(
                    "created trading terminal in cell {} ({} replicas, image {})",
                    terminal.spec.cell, terminal.spec.replicas, terminal.spec.image
                ),
            );
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "tradingTerminal": terminal })))
}

async fn trading_terminal_detail(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let terminal = catalog.trading_terminals.get(&name).ok_or_else(|| {
        ApiError::not_found(
            "trading_terminal_not_found",
            format!("unknown trading terminal {name}"),
        )
    })?;
    let report = validate_catalog(&catalog).scoped(&BTreeSet::from([name.clone()]));
    let cell = catalog
        .cells
        .get(&terminal.spec.cell)
        .map(|cell| cell.name.as_str());
    Ok(Json(json!({
        "tradingTerminal": terminal,
        "resourceVersion": store.object_resource_version(CrdKind::TradingTerminal, &terminal.namespace, &name),
        "service": dns_label(&terminal.name),
        "url": trading_terminal_url(terminal, cell),
        "upstreams": trading_terminal_upstreams(terminal),
        "manifests": {
            "name": format!("{name}-manifests"),
            "url": format!("/api/v1/trading-terminals/{name}/manifests"),
        },
        "validation": report,
    })))
}

async fn trading_terminal_manifests(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let catalog = store.snapshot();
    let objects = render_trading_terminal(&catalog, &name, "")?;
    let mut list = as_list(objects);
    list["metadata"] = json!({
        "name": format!("{name}-manifests"),
        "annotations": { "matching.io/rendered-by": "k8s_control_plane" },
    });
    Ok(Json(list))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpgradeTradingTerminalRequest {
    image: String,
}

async fn upgrade_trading_terminal(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(request): Json<UpgradeTradingTerminalRequest>,
) -> Result<Json<Value>, ApiError> {
    let image = request.image.trim().to_string();
    if image.is_empty() {
        return Err(ApiError::bad_request(
            "image_required",
            "target image must not be empty",
        ));
    }
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let terminal = catalog.trading_terminals.get(&name).cloned().ok_or_else(|| {
                ApiError::not_found(
                    "trading_terminal_not_found",
                    format!("unknown trading terminal {name}"),
                )
            })?;
            if terminal.spec.paused {
                return Err(ApiError::conflict(
                    "trading_terminal_paused",
                    format!("trading terminal {name} is paused; resume it before changing the image"),
                ));
            }
            if terminal.spec.image == image {
                catalog.audit(
                    "api",
                    "upgrade-trading-terminal",
                    &name,
                    format!("unchanged; trading terminal {name} already has image {image}"),
                );
                result = json!({
                    "terminal": name,
                    "image": image,
                    "changed": false,
                    "steps": [],
                    "notes": ["the trading terminal already has this image"],
                });
                return Ok(());
            }
            if let Some(target) = catalog.trading_terminals.get_mut(&name) {
                target.spec.previous_image = Some(target.spec.image.clone());
                target.spec.image = image.clone();
                target.status.phase = crate::model::Phase::Pending;
                target.status.message =
                    "image update requested; operator rolling the terminal Deployment".to_string();
                target.status.conditions.clear();
            }
            let report = validate_catalog(catalog).scoped(&BTreeSet::from([name.clone()]));
            if !report.is_ok() {
                return Err(ApiError::unprocessable(report));
            }
            catalog.audit(
                "api",
                "upgrade-trading-terminal",
                &name,
                format!("{image} on trading terminal {name}; rolling the stateless SPA"),
            );
            result = json!({
                "terminal": name,
                "image": image,
                "changed": true,
                "previousImage": terminal.spec.image,
                "steps": [
                    { "action": "update-deployment", "detail": "operator writes the new image to the terminal Deployment" },
                    { "action": "rolling-update", "detail": "the SPA rolls with maxUnavailable: 0 and one surge pod; existing HTTP connections drain" },
                    { "action": "verify", "detail": "operator reports ready replicas and the advertised URL in TradingTerminal.status" }
                ],
                "notes": [
                    "the terminal is stateless, no quorum: no Raft leader transfer or snapshot is involved",
                    "the GUI links to the terminal WebUI, which proxies /md/* and /demo/api/* itself"
                ],
            });
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "upgrade": result })))
}

async fn rollback_trading_terminal(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let terminal = catalog.trading_terminals.get(&name).cloned().ok_or_else(|| {
                ApiError::not_found(
                    "trading_terminal_not_found",
                    format!("unknown trading terminal {name}"),
                )
            })?;
            if terminal.spec.paused {
                return Err(ApiError::conflict(
                    "trading_terminal_paused",
                    format!("trading terminal {name} is paused; resume it before rolling back"),
                ));
            }
            let Some(previous_image) = terminal
                .spec
                .previous_image
                .clone()
                .filter(|image| !image.trim().is_empty())
            else {
                return Err(ApiError::conflict(
                    "no_previous_image",
                    format!("trading terminal {name} has no previous image to roll back to"),
                ));
            };
            if let Some(target) = catalog.trading_terminals.get_mut(&name) {
                target.spec.previous_image = Some(terminal.spec.image.clone());
                target.spec.image = previous_image.clone();
                target.status.phase = crate::model::Phase::Pending;
                target.status.message =
                    "rollback requested; operator rolling the terminal Deployment".to_string();
                target.status.conditions.clear();
            }
            let report = validate_catalog(catalog).scoped(&BTreeSet::from([name.clone()]));
            if !report.is_ok() {
                return Err(ApiError::unprocessable(report));
            }
            catalog.audit(
                "api",
                "rollback-trading-terminal",
                &name,
                format!(
                    "rolled back trading terminal from {} to {previous_image}; rolling the stateless SPA",
                    terminal.spec.image
                ),
            );
            result = json!({
                "terminal": name,
                "image": previous_image,
                "previousImage": terminal.spec.image,
                "changed": true,
                "steps": [
                    { "action": "update-deployment", "detail": "operator writes the previous image to the terminal Deployment" },
                    { "action": "rolling-update", "detail": "the SPA rolls with maxUnavailable: 0 and one surge pod; existing HTTP connections drain" },
                    { "action": "verify", "detail": "operator reports ready replicas and the advertised URL in TradingTerminal.status" }
                ],
                "notes": ["the terminal is stateless, no quorum: no Raft leader transfer or snapshot is involved"],
            });
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "upgrade": result })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteResourceQuery {
    #[serde(default)]
    confirm: Option<String>,
    #[serde(default)]
    retain_storage: Option<bool>,
}

fn require_delete_confirmation(
    name: &str,
    query: &DeleteResourceQuery,
    headers: &HeaderMap,
    what: &str,
) -> Result<(), ApiError> {
    let header_confirm = headers
        .get("x-confirm-name")
        .and_then(|value| value.to_str().ok())
        .map(str::trim);
    let confirmed =
        query.confirm.as_deref().map(str::trim) == Some(name) || header_confirm == Some(name);
    if !confirmed {
        return Err(ApiError::bad_request(
            "confirmation_required",
            format!(
                "deleting {what} {name} requires typed confirmation (?confirm={name} or X-Confirm-Name: {name})"
            ),
        ));
    }
    Ok(())
}

fn validate_order_system_input(system: &OrderSystem) -> Result<(), ApiError> {
    if system.name.trim().is_empty() {
        return Err(ApiError::bad_request(
            "invalid_name",
            "order-system name is required",
        ));
    }
    if system.spec.cell.trim().is_empty() {
        return Err(ApiError::bad_request(
            "cell_required",
            "spec.cell is required",
        ));
    }
    if system.spec.image.trim().is_empty() {
        return Err(ApiError::bad_request(
            "image_required",
            "spec.image is required",
        ));
    }
    if system.spec.replicas == 0 {
        return Err(ApiError::bad_request(
            "invalid_replicas",
            "spec.replicas must be greater than zero",
        ));
    }
    if system.spec.shards.is_empty() {
        return Err(ApiError::bad_request(
            "shard_required",
            "declare at least one user-ID shard",
        ));
    }
    if system.spec.targets.is_empty() {
        return Err(ApiError::bad_request(
            "target_required",
            "declare at least one engine/symbol target",
        ));
    }
    Ok(())
}

fn validate_trading_terminal_input(terminal: &TradingTerminal) -> Result<(), ApiError> {
    if terminal.name.trim().is_empty() {
        return Err(ApiError::bad_request(
            "invalid_name",
            "trading terminal name is required",
        ));
    }
    if terminal.spec.cell.trim().is_empty() {
        return Err(ApiError::bad_request(
            "cell_required",
            "spec.cell is required",
        ));
    }
    if terminal.spec.image.trim().is_empty() {
        return Err(ApiError::bad_request(
            "image_required",
            "spec.image is required",
        ));
    }
    let ingress = terminal.spec.ingress.trim().trim_end_matches('.');
    if !ingress.is_empty()
        && (ingress.contains("://")
            || ingress.contains('/')
            || ingress.contains(char::is_whitespace)
            || !ingress.split('.').all(|label| !label.is_empty()))
    {
        return Err(ApiError::bad_request(
            "invalid_ingress",
            "spec.ingress must be a bare DNS host, not a URL or a path",
        ));
    }
    Ok(())
}

async fn update_shard(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(mut shard): Json<SymbolShard>,
) -> Result<Json<Value>, ApiError> {
    let body_name = shard.name.trim();
    if !body_name.is_empty() && body_name != name {
        return Err(ApiError::bad_request(
            "name_mismatch",
            format!("body name {body_name} does not match path name {name}"),
        ));
    }
    shard.name = name.clone();
    let baseline = validate_catalog(&store.snapshot());
    let mut updated = None;
    store
        .mutate(|catalog| {
            let existing = catalog.shards.get(&name).cloned().ok_or_else(|| {
                ApiError::not_found("shard_not_found", format!("unknown shard {name}"))
            })?;
            if shard.namespace.trim().is_empty() {
                shard.namespace = existing.namespace.clone();
            }
            shard.status = existing.status.clone();
            catalog.shards.insert(name.clone(), shard.clone());
            let scope = shard_validation_scope(catalog, &name);
            let report = validate_catalog(catalog)
                .new_issues_since(&baseline)
                .scoped(&scope);
            if !report.is_ok() {
                return Err(ApiError::unprocessable(report));
            }
            catalog.audit(
                "api",
                "update-shard",
                &name,
                format!(
                    "updated shard spec ({} replicas, image {})",
                    shard.spec.replicas, shard.spec.image
                ),
            );
            updated = Some(shard.clone());
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "shard": updated })))
}

async fn delete_shard(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Query(query): Query<DeleteResourceQuery>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_delete_confirmation(&name, &query, &headers, "shard")?;
    let retain = query.retain_storage.unwrap_or(true);
    let mut drop = None;
    store
        .mutate(|catalog| {
            drop = Some(provision::drop_shard(catalog, &name, retain)?);
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "deleted": name, "drop": drop })))
}

async fn delete_market_data_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Query(query): Query<DeleteResourceQuery>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_delete_confirmation(&name, &query, &headers, "market-data service")?;
    store
        .mutate(|catalog| {
            let removed = catalog.market_data_services.remove(&name).ok_or_else(|| {
                ApiError::not_found(
                    "market_data_not_found",
                    format!("unknown market-data service {name}"),
                )
            })?;
            catalog.audit(
                "api",
                "delete-market-data",
                &name,
                format!(
                    "deleted market-data service in cell {} ({} replicas)",
                    removed.spec.cell, removed.spec.replicas
                ),
            );
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "deleted": name })))
}

async fn update_order_system(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(mut system): Json<OrderSystem>,
) -> Result<Json<Value>, ApiError> {
    let body_name = system.name.trim();
    if !body_name.is_empty() && body_name != name {
        return Err(ApiError::bad_request(
            "name_mismatch",
            format!("body name {body_name} does not match path name {name}"),
        ));
    }
    system.name = name.clone();
    validate_order_system_input(&system)?;
    let baseline = validate_catalog(&store.snapshot());
    let mut updated = None;
    store
        .mutate(|catalog| {
            let existing = catalog.order_systems.get(&name).cloned().ok_or_else(|| {
                ApiError::not_found(
                    "order_system_not_found",
                    format!("unknown order system {name}"),
                )
            })?;
            if system.namespace.trim().is_empty() {
                system.namespace = existing.namespace.clone();
            }
            system.status = existing.status.clone();
            catalog.order_systems.insert(name.clone(), system.clone());
            let report = validate_catalog(catalog)
                .new_issues_since(&baseline)
                .scoped(&BTreeSet::from([name.clone()]));
            if !report.is_ok() {
                return Err(ApiError::unprocessable(report));
            }
            catalog.audit(
                "api",
                "update-order-system",
                &name,
                format!(
                    "updated order system spec ({} replicas, {} targets)",
                    system.spec.replicas,
                    system.spec.targets.len()
                ),
            );
            updated = Some(system.clone());
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "orderSystem": updated })))
}

async fn delete_order_system(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Query(query): Query<DeleteResourceQuery>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_delete_confirmation(&name, &query, &headers, "order system")?;
    store
        .mutate(|catalog| {
            let removed = catalog.order_systems.remove(&name).ok_or_else(|| {
                ApiError::not_found(
                    "order_system_not_found",
                    format!("unknown order system {name}"),
                )
            })?;
            catalog.audit(
                "api",
                "delete-order-system",
                &name,
                format!(
                    "deleted order system in cell {} ({} user shards)",
                    removed.spec.cell,
                    removed.spec.shards.len()
                ),
            );
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "deleted": name })))
}

async fn update_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(mut service): Json<LedgerService>,
) -> Result<Json<Value>, ApiError> {
    let body_name = service.name.trim();
    if !body_name.is_empty() && body_name != name {
        return Err(ApiError::bad_request(
            "name_mismatch",
            format!("body name {body_name} does not match path name {name}"),
        ));
    }
    service.name = name.clone();
    validate_ledger_service_spec(&service)?;
    let baseline = validate_catalog(&store.snapshot());
    let mut updated = None;
    store
        .mutate(|catalog| {
            let existing = catalog.ledger_services.get(&name).cloned().ok_or_else(|| {
                ApiError::not_found(
                    "ledger_service_not_found",
                    format!("unknown ledger service {name}"),
                )
            })?;
            if service.namespace.trim().is_empty() {
                service.namespace = existing.namespace.clone();
            }
            service.status = existing.status.clone();
            catalog
                .ledger_services
                .insert(name.clone(), service.clone());
            let report = validate_catalog(catalog)
                .new_issues_since(&baseline)
                .scoped(&BTreeSet::from([name.clone()]));
            if !report.is_ok() {
                return Err(ApiError::unprocessable(report));
            }
            catalog.audit(
                "api",
                "update-ledger-service",
                &name,
                format!(
                    "updated spot ledger spec ({} replicas, {} targets)",
                    service.spec.replicas,
                    service.spec.targets.len()
                ),
            );
            updated = Some(service.clone());
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "ledgerService": updated })))
}

async fn delete_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Query(query): Query<DeleteResourceQuery>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_delete_confirmation(&name, &query, &headers, "ledger service")?;
    store
        .mutate(|catalog| {
            let removed = catalog.ledger_services.get(&name).cloned().ok_or_else(|| {
                ApiError::not_found(
                    "ledger_service_not_found",
                    format!("unknown ledger service {name}"),
                )
            })?;
            let mut references = Vec::new();
            for perp in catalog.perp_ledger_services.values() {
                if perp.spec.spot_ledger == name {
                    references.push(format!("PerpLedgerService/{}", perp.name));
                }
            }
            for options in catalog.option_ledger_services.values() {
                if options.spec.spot_ledger == name {
                    references.push(format!("OptionLedgerService/{}", options.name));
                }
            }
            if !references.is_empty() {
                return Err(ApiError::conflict(
                    "ledger_referenced",
                    format!(
                        "ledger service {name} is still referenced by {}",
                        references.join(", ")
                    ),
                ));
            }
            catalog.ledger_services.remove(&name);
            catalog.audit(
                "api",
                "delete-ledger-service",
                &name,
                format!(
                    "deleted spot ledger service in cell {} ({} voters)",
                    removed.spec.cell, removed.spec.replicas
                ),
            );
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "deleted": name })))
}

async fn update_perp_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(mut service): Json<PerpLedgerService>,
) -> Result<Json<Value>, ApiError> {
    let body_name = service.name.trim();
    if !body_name.is_empty() && body_name != name {
        return Err(ApiError::bad_request(
            "name_mismatch",
            format!("body name {body_name} does not match path name {name}"),
        ));
    }
    service.name = name.clone();
    validate_perp_ledger_service_spec(&service)?;
    let baseline = validate_catalog(&store.snapshot());
    let mut updated = None;
    store
        .mutate(|catalog| {
            let existing = catalog
                .perp_ledger_services
                .get(&name)
                .cloned()
                .ok_or_else(|| {
                    ApiError::not_found(
                        "perp_ledger_service_not_found",
                        format!("unknown perp ledger service {name}"),
                    )
                })?;
            if service.namespace.trim().is_empty() {
                service.namespace = existing.namespace.clone();
            }
            service.status = existing.status.clone();
            catalog
                .perp_ledger_services
                .insert(name.clone(), service.clone());
            let report = validate_catalog(catalog)
                .new_issues_since(&baseline)
                .scoped(&BTreeSet::from([name.clone()]));
            if !report.is_ok() {
                return Err(ApiError::unprocessable(report));
            }
            catalog.audit(
                "api",
                "update-perp-ledger-service",
                &name,
                format!(
                    "updated perp ledger spec ({} replicas, {} markets)",
                    service.spec.replicas,
                    service.spec.markets.len()
                ),
            );
            updated = Some(service.clone());
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "perpLedgerService": updated })))
}

async fn delete_perp_ledger_service(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Query(query): Query<DeleteResourceQuery>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_delete_confirmation(&name, &query, &headers, "perp ledger service")?;
    store
        .mutate(|catalog| {
            let removed = catalog.perp_ledger_services.remove(&name).ok_or_else(|| {
                ApiError::not_found(
                    "perp_ledger_service_not_found",
                    format!("unknown perp ledger service {name}"),
                )
            })?;
            catalog.audit(
                "api",
                "delete-perp-ledger-service",
                &name,
                format!(
                    "deleted perp ledger service in cell {} ({} voters, {} markets)",
                    removed.spec.cell,
                    removed.spec.replicas,
                    removed.spec.markets.len()
                ),
            );
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "deleted": name })))
}

async fn update_trading_terminal(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Json(mut terminal): Json<TradingTerminal>,
) -> Result<Json<Value>, ApiError> {
    let body_name = terminal.name.trim();
    if !body_name.is_empty() && body_name != name {
        return Err(ApiError::bad_request(
            "name_mismatch",
            format!("body name {body_name} does not match path name {name}"),
        ));
    }
    terminal.name = name.clone();
    terminal.spec.ingress = terminal
        .spec
        .ingress
        .trim()
        .trim_end_matches('.')
        .to_string();
    validate_trading_terminal_input(&terminal)?;
    let baseline = validate_catalog(&store.snapshot());
    let mut updated = None;
    store
        .mutate(|catalog| {
            let existing = catalog
                .trading_terminals
                .get(&name)
                .cloned()
                .ok_or_else(|| {
                    ApiError::not_found(
                        "trading_terminal_not_found",
                        format!("unknown trading terminal {name}"),
                    )
                })?;
            if terminal.namespace.trim().is_empty() {
                terminal.namespace = existing.namespace.clone();
            }
            terminal.status = existing.status.clone();
            catalog
                .trading_terminals
                .insert(name.clone(), terminal.clone());
            let report = validate_catalog(catalog)
                .new_issues_since(&baseline)
                .scoped(&BTreeSet::from([name.clone()]));
            if !report.is_ok() {
                return Err(ApiError::unprocessable(report));
            }
            catalog.audit(
                "api",
                "update-trading-terminal",
                &name,
                format!(
                    "updated trading terminal spec ({} replicas, image {})",
                    terminal.spec.replicas, terminal.spec.image
                ),
            );
            updated = Some(terminal.clone());
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "tradingTerminal": updated })))
}

async fn delete_trading_terminal(
    State(store): State<Arc<Store>>,
    Path(name): Path<String>,
    Query(query): Query<DeleteResourceQuery>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_delete_confirmation(&name, &query, &headers, "trading terminal")?;
    store
        .mutate(|catalog| {
            let removed = catalog.trading_terminals.remove(&name).ok_or_else(|| {
                ApiError::not_found(
                    "trading_terminal_not_found",
                    format!("unknown trading terminal {name}"),
                )
            })?;
            catalog.audit(
                "api",
                "delete-trading-terminal",
                &name,
                format!(
                    "deleted trading terminal in cell {} ({} replicas)",
                    removed.spec.cell, removed.spec.replicas
                ),
            );
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "deleted": name })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OperationsQuery {
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    q: Option<String>,
}

async fn operations_list(
    State(store): State<Arc<Store>>,
    Query(query): Query<OperationsQuery>,
) -> Json<Value> {
    let tokens = query
        .q
        .as_deref()
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    let filtered: Vec<OperationRecord> = store
        .operations(500)
        .into_iter()
        .filter(|record| {
            optional_filter_matches(&query.state, &record.state)
                && optional_filter_matches(&query.method, &record.method)
                && query
                    .path
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .is_none_or(|expected| record.path.contains(expected))
                && matches_tokens(
                    &tokens,
                    &format!(
                        "{} {} {} {} {} {}",
                        record.id,
                        record.request_id,
                        record.method,
                        record.path,
                        record.actor,
                        record.error
                    ),
                )
        })
        .collect();
    let total = filtered.len();
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let offset = query.offset.unwrap_or(0).min(total);
    let items: Vec<OperationRecord> = filtered.into_iter().skip(offset).take(limit).collect();
    let has_more = offset + items.len() < total;
    Json(json!({
        "items": items,
        "total": total,
        "offset": offset,
        "limit": limit,
        "hasMore": has_more,
        "nextOffset": has_more.then_some(offset + limit),
    }))
}

async fn operation_detail(
    State(store): State<Arc<Store>>,
    Path(id): Path<String>,
) -> Result<Json<OperationRecord>, ApiError> {
    store.operation(&id).map(Json).ok_or_else(|| {
        ApiError::not_found("operation_not_found", format!("unknown operation {id}"))
    })
}

async fn operation_events(
    State(store): State<Arc<Store>>,
    Path(id): Path<String>,
) -> Result<Sse<impl futures::Stream<Item = Result<Event, std::convert::Infallible>>>, ApiError> {
    let record = store.operation(&id).ok_or_else(|| {
        ApiError::not_found("operation_not_found", format!("unknown operation {id}"))
    })?;
    let receiver = store.subscribe_operations();
    let stream =
        futures::stream::unfold((receiver, Some(record)), move |(mut receiver, initial)| {
            let id = id.clone();
            async move {
                if let Some(record) = initial {
                    let data = serde_json::to_string(&record).unwrap_or_default();
                    let event = Event::default().event("operation").data(data);
                    return Some((
                        Ok::<Event, std::convert::Infallible>(event),
                        (receiver, None),
                    ));
                }
                loop {
                    match receiver.recv().await {
                        Ok(record) if record.id == id => {
                            let data = serde_json::to_string(&record).unwrap_or_default();
                            let event = Event::default().event("operation").data(data);
                            return Some((
                                Ok::<Event, std::convert::Infallible>(event),
                                (receiver, None),
                            ));
                        }
                        Ok(_) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                    }
                }
            }
        });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

async fn validate(State(store): State<Arc<Store>>) -> Json<Value> {
    let catalog = store.snapshot();
    let report = validate_catalog(&catalog);
    Json(json!({
        "report": report,
        "ok": report.is_ok(),
        "text": report.to_text(),
    }))
}

async fn upsert_bundle(
    State(store): State<Arc<Store>>,
    Json(bundle): Json<ShardBundle>,
) -> Result<Json<Value>, ApiError> {
    let bundle_report = validate_bundle(&bundle);
    if !bundle_report.is_ok() {
        return Err(ApiError::unprocessable(bundle_report));
    }
    let shard = bundle.shard.name.clone();
    let mut result = Value::Null;
    store
        .mutate(|catalog| {
            let mut candidate = catalog.clone();
            candidate.insert_bundle(bundle.clone());
            let report = validate_catalog(&candidate);
            if !report.is_ok() {
                return Err(ApiError::unprocessable(report));
            }
            catalog.insert_bundle(bundle.clone());
            catalog.audit(
                "api",
                "upsert-bundle",
                &shard,
                format!(
                    "{} symbols, {} deployments",
                    bundle.symbols.len(),
                    bundle.deployments.len()
                ),
            );
            let report = validate_catalog(catalog);
            result = catalog_value(catalog, &report);
            Ok(())
        })
        .await?;
    Ok(Json(result))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AuditQuery {
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    actor: Option<String>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default, alias = "request_id")]
    request_id: Option<String>,
    #[serde(default, alias = "operation_id")]
    operation_id: Option<String>,
    #[serde(default, alias = "approval_id")]
    approval_id: Option<String>,
    #[serde(default)]
    from: Option<u64>,
    #[serde(default)]
    to: Option<u64>,
    #[serde(default)]
    format: Option<String>,
}

fn audit_matches(entry: &AuditEntry, query: &AuditQuery) -> bool {
    let contains = |value: &str, needle: &Option<String>| {
        needle
            .as_deref()
            .map(str::trim)
            .filter(|needle| !needle.is_empty())
            .is_none_or(|needle| {
                value
                    .to_ascii_lowercase()
                    .contains(&needle.to_ascii_lowercase())
            })
    };
    if !contains(&entry.actor, &query.actor)
        || !contains(&entry.action, &query.action)
        || !contains(&entry.target, &query.target)
        || !contains(&entry.request_id, &query.request_id)
        || !contains(&entry.operation_id, &query.operation_id)
        || !contains(&entry.approval_id, &query.approval_id)
    {
        return false;
    }
    if let Some(from) = query.from
        && entry.at < from
    {
        return false;
    }
    if let Some(to) = query.to
        && entry.at > to
    {
        return false;
    }
    if let Some(needle) = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|needle| !needle.is_empty())
    {
        let haystack = format!(
            "{} {} {} {} {} {} {}",
            entry.actor,
            entry.action,
            entry.target,
            entry.detail,
            entry.reason,
            entry.request_id,
            serde_json::to_string(&entry.diff).unwrap_or_default()
        );
        if !haystack
            .to_ascii_lowercase()
            .contains(&needle.to_ascii_lowercase())
        {
            return false;
        }
    }
    true
}

fn filtered_audit(store: &Store, query: &AuditQuery) -> Vec<AuditEntry> {
    let catalog = store.snapshot();
    catalog
        .audit_newest_first()
        .into_iter()
        .filter(|entry| audit_matches(entry, query))
        .collect()
}

async fn audit(State(store): State<Arc<Store>>, Query(query): Query<AuditQuery>) -> Json<Value> {
    let filtered = filtered_audit(&store, &query);
    let total = filtered.len();
    let offset = query.offset.unwrap_or(0);
    let limit = query.limit.unwrap_or(50).clamp(1, 500);
    let items: Vec<AuditEntry> = filtered.into_iter().skip(offset).take(limit).collect();
    let has_more = offset + items.len() < total;
    Json(json!({
        "items": items,
        "total": total,
        "offset": offset,
        "limit": limit,
        "hasMore": has_more,
        "nextOffset": has_more.then_some(offset + limit),
        "persistent": store.audit_log_path().is_some(),
    }))
}

fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

async fn audit_export(
    State(store): State<Arc<Store>>,
    Query(query): Query<AuditQuery>,
) -> Result<Response, ApiError> {
    let entries = filtered_audit(&store, &query);
    let format = query
        .format
        .as_deref()
        .unwrap_or("csv")
        .to_ascii_lowercase();
    let (content_type, extension, body) = match format.as_str() {
        "csv" => {
            let mut out = String::from(
                "id,at,atMs,actor,source,action,target,detail,reason,requestId,operationId,approvalId,before,after,diff\n",
            );
            for entry in &entries {
                let before = serde_json::to_string(&entry.before).unwrap_or_default();
                let after = serde_json::to_string(&entry.after).unwrap_or_default();
                let diff = serde_json::to_string(&entry.diff).unwrap_or_default();
                out.push_str(&format!(
                    "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}\n",
                    entry.id,
                    entry.at,
                    entry.at_ms,
                    csv_field(&entry.actor),
                    csv_field(&entry.source),
                    csv_field(&entry.action),
                    csv_field(&entry.target),
                    csv_field(&entry.detail),
                    csv_field(&entry.reason),
                    csv_field(&entry.request_id),
                    csv_field(&entry.operation_id),
                    csv_field(&entry.approval_id),
                    csv_field(&before),
                    csv_field(&after),
                    csv_field(&diff),
                ));
            }
            ("text/csv; charset=utf-8", "csv", out)
        }
        "jsonl" | "ndjson" => {
            let mut out = String::new();
            for entry in &entries {
                out.push_str(
                    &serde_json::to_string(entry)
                        .map_err(|error| ApiError::internal(format!("encode audit: {error}")))?,
                );
                out.push('\n');
            }
            ("application/x-ndjson; charset=utf-8", "jsonl", out)
        }
        "json" => (
            "application/json; charset=utf-8",
            "json",
            serde_json::to_string_pretty(&entries)
                .map_err(|error| ApiError::internal(format!("encode audit: {error}")))?,
        ),
        other => {
            return Err(ApiError::bad_request(
                "audit_format",
                format!("unknown audit export format {other:?}; use csv|jsonl|json"),
            ));
        }
    };
    Ok((
        [
            (header::CONTENT_TYPE, content_type.to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"control-plane-audit.{extension}\""),
            ),
        ],
        body,
    )
        .into_response())
}

/// Derived cluster-level numbers for the GUI.
pub fn cluster_totals(catalog: &Catalog) -> BTreeMap<String, u64> {
    let mut totals = BTreeMap::new();
    totals.insert("cells".to_string(), catalog.cells.len() as u64);
    totals.insert("shards".to_string(), catalog.shards.len() as u64);
    totals.insert("symbols".to_string(), catalog.symbols.len() as u64);
    totals.insert(
        "processes".to_string(),
        catalog
            .deployments
            .values()
            .filter(|deployment| deployment.spec.desired_state != DeploymentState::Disabled)
            .count() as u64,
    );
    totals
}

pub fn format_cpu(millis: u64) -> String {
    if millis.is_multiple_of(1000) {
        format!("{}", millis / 1000)
    } else {
        format!("{millis}m")
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KI: u64 = 1024;
    const MI: u64 = 1024 * KI;
    const GI: u64 = 1024 * MI;
    if bytes >= GI && bytes.is_multiple_of(GI) {
        format!("{}Gi", bytes / GI)
    } else if bytes >= MI && bytes.is_multiple_of(MI) {
        format!("{}Mi", bytes / MI)
    } else if bytes >= KI && bytes.is_multiple_of(KI) {
        format!("{}Ki", bytes / KI)
    } else {
        format!("{bytes}")
    }
}

/// Serialize only the fields the GUI needs from a plan step. Kept public so tests can reuse it.
pub fn step_summary(step: &PlanStep) -> String {
    match step.action {
        Action::InitCluster => format!("init {} ({})", step.target, step.voters.len()),
        Action::TransferLeader => format!("transfer leader for {}", step.target),
        Action::RestartPod => format!("restart {}", step.target),
        _ => format!(
            "{} {}",
            crate::reconcile::action_name(step.action),
            step.target
        ),
    }
}

/// The public list of objects in the catalog (used by tests and the GUI's export button).
pub fn export(catalog: &Catalog) -> Value {
    json!({
        "cells": catalog.cells.values().collect::<Vec<&Cell>>(),
        "shards": catalog.shards.values().collect::<Vec<&SymbolShard>>(),
        "symbols": catalog.symbols.values().collect::<Vec<&TradingSymbol>>(),
        "deployments": catalog.deployments.values().collect::<Vec<&SymbolDeployment>>(),
        "routes": catalog.routes.values().collect::<Vec<&SymbolRoute>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[test]
    fn live_symbols_merge_discovered_and_static_entries() {
        let discovery = json!({
            "symbols": {
                "dynusd": {
                    "state": "ready",
                    "ready": true,
                    "history_ready": true,
                    "registration_id": "reg-dynusd",
                    "symbol_id": 77,
                    "family": "dyn",
                    "product": "spot",
                    "feed": { "transport": "nats", "stream_base": 2011 },
                    "last_seen_ms": 1_000,
                    "age_ms": 5,
                }
            }
        });
        let ready = json!({
            "symbols": {
                "dynusd": {
                    "ready": true,
                    "snapshot_seen": true,
                    "depth_stale": false,
                    "heartbeat_fresh": true,
                    "last_ts_ms": 1_500,
                    "event_watermark_ms": 1_500,
                },
                "eurusd": {
                    "ready": false,
                    "snapshot_seen": false,
                    "depth_stale": true,
                    "heartbeat_fresh": false,
                }
            }
        });
        let rows = merge_live_symbols(Some(&discovery), Some(&ready), None, &BTreeSet::new());
        assert_eq!(2, rows.len());
        assert_eq!("dynusd", rows[0]["symbol"]);
        assert_eq!(true, rows[0]["discovered"]);
        assert_eq!("reg-dynusd", rows[0]["registration_id"]);
        assert_eq!(true, rows[0]["snapshot_seen"]);
        assert_eq!(false, rows[0]["quarantined"]);
        assert_eq!("eurusd", rows[1]["symbol"]);
        assert_eq!(false, rows[1]["discovered"]);
        assert_eq!(false, rows[1]["ready"]);
    }

    #[test]
    fn live_symbols_merge_agrees_on_quarantine_and_includes_quarantine_only_rows() {
        let discovery = json!({
            "symbols": {
                "qqq-261216-690-p": {
                    "state": "quarantined",
                    "ready": false,
                    "quarantined": true,
                    "quarantine_reason": "feed semantic identity violated; symbol quarantined",
                    "history_ready": true,
                    "registration_id": "reg-qqq",
                    "symbol_id": 145,
                },
                "eurusd": {
                    "state": "ready",
                    "ready": true,
                    "quarantined": false,
                    "history_ready": true,
                    "registration_id": "reg-eur",
                    "symbol_id": 1,
                }
            },
            "quarantined": [
                {
                    "ts_ms": 1000,
                    "first_seen_ms": 900,
                    "registration_id": "reg-btc",
                    "symbol": "btcusdt",
                    "symbol_id": 2,
                    "family": "btc",
                    "product": "spot",
                    "reason": "feed start failed: TDengine unavailable",
                    "retryable": true,
                    "attempts": 2,
                    "next_retry_ms": 1700
                }
            ],
            "quarantined_count": 1
        });
        let ready = json!({
            "symbols": {
                "qqq-261216-690-p": {
                    "ready": false,
                    "discovered": true,
                    "state": "quarantined",
                    "quarantined": true,
                    "quarantine_reason": "feed semantic identity violated; symbol quarantined",
                    "semantic_error": "feed semantic identity violated; symbol quarantined",
                },
                "eurusd": {
                    "ready": false,
                    "discovered": true,
                    "quarantined": false,
                    "snapshot_seen": true,
                }
            }
        });
        let rows = merge_live_symbols(Some(&discovery), Some(&ready), None, &BTreeSet::new());
        let by_symbol: BTreeMap<&str, &Value> = rows
            .iter()
            .map(|row| (row["symbol"].as_str().unwrap(), row))
            .collect();
        assert_eq!(3, rows.len());
        let qqq = by_symbol["qqq-261216-690-p"];
        assert_eq!(false, qqq["ready"]);
        assert_eq!(true, qqq["quarantined"]);
        assert_eq!("quarantined", qqq["state"]);
        assert_eq!(
            "feed semantic identity violated; symbol quarantined",
            qqq["quarantine_reason"]
        );
        assert_eq!(
            false, qqq["history_ready"],
            "a quarantined symbol must not render as history-ready"
        );
        assert_eq!(false, qqq["synthetic"]);
        // Discovery says ready but /ready is not ready: the merged view must
        // not report ready (the two endpoints have to agree).
        let eur = by_symbol["eurusd"];
        assert_eq!(false, eur["ready"]);
        let btc = by_symbol["btcusdt"];
        assert_eq!(false, btc["ready"]);
        assert_eq!(true, btc["quarantined"]);
        assert_eq!("quarantined", btc["state"]);
        assert_eq!("reg-btc", btc["registration_id"]);
        assert_eq!(2, btc["quarantine_attempts"]);
        assert_eq!(true, btc["quarantine_retryable"]);
        assert_eq!(1700, btc["next_retry_ms"]);
    }

    #[tokio::test]
    async fn service_json_fetch_accepts_a_503_ready_body() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/ready",
            get(|| async {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"ready": false, "symbols": {}})),
                )
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::new();
        let value = fetch_service_json(&client, &format!("http://{addr}/ready"))
            .await
            .expect("ready body");
        assert_eq!(false, value["ready"]);
    }

    #[test]
    fn live_symbols_merge_handles_partial_sources() {
        let discovery = json!({
            "symbols": {
                "x": {
                    "state": "subscribed",
                    "ready": false,
                    "history_ready": false,
                    "registration_id": "reg-x",
                    "symbol_id": 9,
                }
            }
        });
        let ready = json!({
            "symbols": {
                "x": {
                    "ready": false,
                    "snapshot_seen": true,
                    "discovered": false,
                }
            }
        });
        let rows = merge_live_symbols(Some(&discovery), Some(&ready), None, &BTreeSet::new());
        assert_eq!(1, rows.len());
        assert_eq!(true, rows[0]["discovered"]);
        assert_eq!("reg-x", rows[0]["registration_id"]);
        assert_eq!(true, rows[0]["snapshot_seen"]);
        assert_eq!(false, rows[0]["ready"]);

        let discovery_only = merge_live_symbols(Some(&discovery), None, None, &BTreeSet::new());
        assert_eq!(1, discovery_only.len());
        assert_eq!(Value::Null, discovery_only[0]["snapshot_seen"]);

        let ready_only = merge_live_symbols(None, Some(&ready), None, &BTreeSet::new());
        assert_eq!(1, ready_only.len());
        assert_eq!(false, ready_only[0]["discovered"]);
        assert_eq!(Value::Null, ready_only[0]["registration_id"]);
    }

    #[test]
    fn live_symbols_merge_populates_subscribers_and_marks_synthetic_streams() {
        let discovery = json!({
            "symbols": {
                "eurusd": {
                    "state": "ready",
                    "ready": true,
                    "history_ready": true,
                    "registration_id": "reg-eur",
                    "symbol_id": 1,
                },
                "qqq-261216-690-p": {
                    "state": "quarantined",
                    "ready": false,
                    "quarantined": true,
                    "quarantine_reason": "feed semantic identity violated",
                    "history_ready": true,
                    "registration_id": "reg-qqq",
                    "symbol_id": 145,
                    "family": "qqq",
                    "product": "option",
                }
            }
        });
        let ready = json!({
            "symbols": {
                "eurusd": {
                    "ready": true,
                    "history_ready": true,
                    "synthetic": false,
                    "snapshot_seen": true,
                },
                "qqq-261216-690-p": {
                    "ready": false,
                    "quarantined": true,
                    "quarantine_reason": "feed semantic identity violated",
                    "streams": 0,
                    "subscribers": 0,
                },
                "!index": {
                    "ready": false,
                    "history_ready": false,
                    "streams": 0,
                    "subscribers": 0,
                },
                "!optionsymbol": {
                    "ready": false,
                    "streams": 0,
                    "subscribers": 1,
                },
                "qqq": {
                    "ready": false,
                    "streams": 1,
                    "subscribers": 2,
                },
                "usdjpy": {
                    "ready": true,
                    "synthetic": false,
                    "history_ready": true,
                    "symbol_id": 7,
                    "streams": 2,
                    "subscribers": 3,
                }
            }
        });
        let metrics = json!({
            "symbols": {
                "eurusd": { "synthetic": false, "streams": 4, "subscribers": 11 },
                "usdjpy": { "synthetic": false, "streams": 9, "subscribers": 99 },
                "qqq": { "synthetic": true, "streams": 5, "subscribers": 6 }
            }
        });
        let synthetic_names = BTreeSet::from(["qqq".to_string()]);
        let rows = merge_live_symbols(
            Some(&discovery),
            Some(&ready),
            Some(&metrics),
            &synthetic_names,
        );
        let by_symbol: BTreeMap<&str, &Value> = rows
            .iter()
            .map(|row| (row["symbol"].as_str().unwrap(), row))
            .collect();
        let eurusd = by_symbol["eurusd"];
        assert_eq!(
            11, eurusd["subscribers"],
            "metrics fills ready-less subscribers"
        );
        assert_eq!(4, eurusd["streams"]);
        assert_eq!(false, eurusd["synthetic"]);
        assert_eq!(true, eurusd["tradable"]);
        assert_eq!(true, eurusd["history_ready"]);
        let usdjpy = by_symbol["usdjpy"];
        assert_eq!(3, usdjpy["subscribers"], "ready values win over metrics");
        assert_eq!(2, usdjpy["streams"]);
        assert_eq!(false, usdjpy["synthetic"]);
        let qqq = by_symbol["qqq"];
        assert_eq!(true, qqq["synthetic"], "catalog derived name is pseudo");
        assert_eq!(false, qqq["tradable"]);
        assert_eq!(2, qqq["subscribers"]);
        let index = by_symbol["!index"];
        assert_eq!(true, index["synthetic"]);
        assert_eq!(false, index["tradable"]);
        assert_eq!(true, by_symbol["!optionsymbol"]["synthetic"]);
        let quarantined = by_symbol["qqq-261216-690-p"];
        assert_eq!(false, quarantined["history_ready"]);
        assert_eq!(false, quarantined["synthetic"]);
        assert_eq!(0, quarantined["subscribers"]);
    }

    #[test]
    fn live_symbols_body_reports_quarantines_counters_and_partial_errors() {
        let discovery = json!({
            "enabled": true,
            "connected": true,
            "live": 1,
            "quarantined_count": 1,
            "feed_quarantined_count": 2,
            "symbols": {
                "eurusd": {
                    "state": "ready",
                    "ready": true,
                    "history_ready": true,
                    "registration_id": "reg-eur",
                    "symbol_id": 1,
                    "last_seen_ms": 1_950,
                    "age_ms": 50,
                }
            },
            "quarantined": [{
                "ts_ms": 1_700,
                "first_seen_ms": 1_000,
                "registration_id": "reg-qqq",
                "symbol": "qqq-261216-690-p",
                "symbol_id": 145,
                "family": "qqq",
                "product": "option",
                "reason": "feed start failed: TDengine unavailable",
                "retryable": true,
                "attempts": 3,
                "next_retry_ms": 2_000
            }],
            "counters": {
                "registered_total": 5,
                "rejected_total": 1,
                "parse_errors_total": 7,
                "retry_attempts_total": 4,
                "quarantine_recovered_total": 2
            }
        });
        let metrics = json!({
            "symbols": {
                "eurusd": { "streams": 2, "subscribers": 5 }
            }
        });
        let body = live_symbols_body(
            Ok(&discovery),
            Err("ready: timeout"),
            Ok(&metrics),
            &BTreeSet::new(),
            2_000,
        );
        assert_eq!(true, body["reachable"]);
        assert_eq!("ready: timeout", body["error"]);
        let partial = body["partialErrors"].as_array().unwrap();
        assert_eq!(1, partial.len());
        assert_eq!("ready", partial[0]["source"]);
        assert_eq!("ready: timeout", partial[0]["error"]);
        let quarantined = body["quarantined"].as_array().unwrap();
        assert_eq!(1, quarantined.len());
        assert_eq!("qqq-261216-690-p", quarantined[0]["symbol"]);
        assert_eq!(
            "feed start failed: TDengine unavailable",
            quarantined[0]["reason"]
        );
        assert_eq!(
            "feed start failed: TDengine unavailable",
            quarantined[0]["quarantine_reason"]
        );
        assert_eq!(3, quarantined[0]["quarantine_attempts"]);
        assert_eq!(true, quarantined[0]["quarantine_retryable"]);
        assert_eq!(1_000, quarantined[0]["age_ms"]);
        assert_eq!(1, body["quarantinedCount"]);
        assert_eq!(7, body["counters"]["parse_errors_total"]);
        assert_eq!(1, body["counters"]["rejected_total"]);
        assert_eq!(4, body["counters"]["retry_attempts_total"]);
        assert_eq!(1, body["counters"]["quarantined_count"]);
        assert_eq!(2, body["counters"]["feed_quarantined_count"]);
        assert_eq!(2, body["summary"]["total"]);
        assert_eq!(2, body["summary"]["tradable"]);
        assert_eq!(5, body["summary"]["subscribers"]);

        let ready = json!({
            "ready": false,
            "tasks_healthy": false,
            "tasks": {
                "history": { "running": false, "error": "tdengine down" }
            },
            "history": {
                "enabled": true,
                "ready": false,
                "degraded": true,
                "store_available": true,
                "writer": {
                    "blocked_windows": 2,
                    "input_incomplete_symbols": 1,
                    "seal_lag_exceeded": true,
                    "max_seal_lag_ms": 1_500
                },
                "dropped_events": 9
            },
            "discovery": { "enabled": true, "transport_ready": false },
            "symbols": {
                "eurusd": { "ready": true, "history_ready": true, "synthetic": false },
                "!index": { "ready": false, "synthetic": true },
                "qqq": { "ready": false, "synthetic": false }
            }
        });
        let synthetic_names = BTreeSet::from(["qqq".to_string()]);
        let body = live_symbols_body(
            Ok(&discovery),
            Ok(&ready),
            Err("metrics: timeout"),
            &synthetic_names,
            2_000,
        );
        assert_eq!("metrics: timeout", body["error"]);
        let errors: Vec<(&str, &str)> = body["partialErrors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                (
                    entry["source"].as_str().unwrap(),
                    entry["error"].as_str().unwrap(),
                )
            })
            .collect();
        assert!(
            errors.contains(&("metrics", "metrics: timeout")),
            "{errors:?}"
        );
        assert!(
            errors.contains(&("task", "history: tdengine down")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|(source, message)| *source == "history"
                && message.contains("2 blocked windows")
                && message.contains("1 input-incomplete symbols")
                && message.contains("seal lag 1500 ms")
                && message.contains("9 dropped events")),
            "{errors:?}"
        );
        assert!(
            errors.contains(&("discovery", "discovery transport is disconnected")),
            "{errors:?}"
        );
        assert_eq!(4, body["summary"]["total"]);
        assert_eq!(2, body["summary"]["tradable"]);
        assert_eq!(2, body["summary"]["synthetic"]);
    }

    fn app() -> Router {
        router(Arc::new(Store::in_memory(true)))
    }

    async fn get_json(uri: &str) -> (StatusCode, Value) {
        let response = app()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    async fn post_json(uri: &str, body: Value) -> (StatusCode, Value) {
        let response = app()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    async fn put_json_to(app: Router, uri: &str, body: Value) -> (StatusCode, Value) {
        let response = app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(uri)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    async fn get_json_from(app: Router, uri: &str) -> (StatusCode, Value) {
        let response = app
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn post_json_to(app: Router, uri: &str, body: Value) -> (StatusCode, Value) {
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn symbol_body(name: &str, id: u32) -> Value {
        json!({
            "name": name,
            "namespace": "",
            "spec": {
                "symbolId": id,
                "base": { "code": "USD", "class": "fiat", "decimals": 2 },
                "quote": { "code": "JPY", "class": "fiat", "decimals": 0 },
                "priceDecimals": 3,
                "priceTick": "0.001",
                "baseLot": "0.01",
                "feeAssetPolicy": "received",
                "stp": "off",
                "owner": "test",
                "generation": 1
            }
        })
    }

    #[tokio::test]
    async fn catalog_and_health_are_served() {
        let (status, body) = get_json("/api/v1/health").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "ok");
        assert_eq!(body["counts"]["shards"], 3);
        let (status, body) = get_json("/api/v1/catalog").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["counts"]["symbols"], 3);
        assert_eq!(body["validation"]["errors"].as_array().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn health_ready_components_logs_and_metrics_contract() {
        let (status, body) = get_json("/api/v1/health").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["status"], "ok");
        assert_eq!(body["ready"], true);
        assert_eq!(body["components"]["validation"]["status"], "ok");
        assert_eq!(body["components"]["validation"]["fields"]["errors"], 0);
        assert_eq!(body["components"]["operator"]["status"], "not-applicable");
        assert_eq!(body["components"]["backup"]["status"], "not-applicable");
        assert_eq!(body["components"]["crdWatches"]["status"], "not-applicable");

        let (status, ready) = get_json("/api/v1/ready").await;
        assert_eq!(status, StatusCode::OK, "{ready}");
        assert_eq!(ready["ready"], true);

        let (status, logs) = get_json("/api/v1/logs?pod=fx-eu-01-0").await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{logs}");
        assert_eq!(logs["error"], "logs_unavailable");

        let (status, logs) = get_json("/api/v1/logs").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{logs}");
        assert_eq!(logs["error"], "logs_query");

        let (status, metrics) = get_json("/api/v1/operator/metrics").await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{metrics}");
        assert_eq!(metrics["error"], "operator_metrics_unavailable");
    }

    #[tokio::test]
    async fn mutations_record_operations_and_replay_idempotency_keys() {
        use futures::StreamExt;

        let store = Arc::new(Store::in_memory(true));
        let app = || router(store.clone());
        let mut shard = store.snapshot().shards["fx-eu-01"].clone();
        shard.name = "fx-eu-09".to_string();
        shard.spec.network.http_base_port = 21201;
        shard.status = Default::default();
        let body = serde_json::to_value(&shard).unwrap();
        let send = |body: Value, key: Option<&str>| {
            let app = app();
            let key = key.map(str::to_string);
            async move {
                let mut builder = Request::builder()
                    .method("POST")
                    .uri("/api/v1/shards")
                    .header("content-type", "application/json")
                    .header("x-request-id", "trace-op-create");
                if let Some(key) = key {
                    builder = builder.header("idempotency-key", key);
                }
                let response = app
                    .oneshot(builder.body(Body::from(body.to_string())).unwrap())
                    .await
                    .unwrap();
                let status = response.status();
                let operation_id = response
                    .headers()
                    .get("x-operation-id")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                let replayed = response
                    .headers()
                    .get("idempotency-replayed")
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_string);
                let bytes = response.into_body().collect().await.unwrap().to_bytes();
                let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                (status, body, operation_id, replayed)
            }
        };

        let (status, first, op_id, replayed) = send(body.clone(), Some("create-fx-eu-09")).await;
        assert_eq!(status, StatusCode::OK, "{first}");
        assert!(op_id.starts_with("op-"), "{op_id}");
        assert!(replayed.is_none());
        assert_eq!(first["shard"]["name"], "fx-eu-09");

        let (status, second, replay_op, replayed) =
            send(body.clone(), Some("create-fx-eu-09")).await;
        assert_eq!(status, StatusCode::OK, "{second}");
        assert_eq!(second, first);
        assert_eq!(replay_op, op_id);
        assert_eq!(replayed.as_deref(), Some("true"));
        assert_eq!(store.snapshot().shards.len(), 4);

        let mut other = body.clone();
        other["name"] = json!("fx-eu-10");
        other["spec"]["network"]["httpBasePort"] = json!(21221);
        let (status, conflict, _, _) = send(other, Some("create-fx-eu-09")).await;
        assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
        assert_eq!(conflict["error"], "idempotency_key_conflict");

        let long_key = "k".repeat(129);
        let (status, invalid, _, _) = send(body, Some(&long_key)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");
        assert_eq!(invalid["error"], "invalid_idempotency_key");

        let (status, operations) = get_json_from(app(), "/api/v1/operations?limit=10").await;
        assert_eq!(status, StatusCode::OK, "{operations}");
        let operation = operations["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == op_id.as_str())
            .expect("operation recorded");
        assert_eq!(operation["state"], "succeeded");
        assert_eq!(operation["status"], 200);
        assert_eq!(operation["method"], "POST");
        assert_eq!(operation["path"], "/api/v1/shards");
        assert_eq!(operation["requestId"], "trace-op-create");
        assert_eq!(operation["idempotencyKey"], "create-fx-eu-09");
        assert_eq!(operation["result"]["shard"]["name"], "fx-eu-09");

        let (status, detail) = get_json_from(app(), &format!("/api/v1/operations/{op_id}")).await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        assert_eq!(detail["id"], op_id.as_str());

        let (status, missing) = get_json_from(app(), "/api/v1/operations/nope").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
        assert_eq!(missing["error"], "operation_not_found");

        let response = app()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/operations/{op_id}/events"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .starts_with("text/event-stream")
        );
        let mut stream = response.into_body().into_data_stream();
        let frame = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
            .await
            .expect("SSE event before timeout")
            .expect("stream item")
            .expect("frame bytes");
        let text = String::from_utf8_lossy(&frame);
        assert!(text.contains("event: operation"), "{text}");
        assert!(text.contains(&op_id), "{text}");
    }

    #[tokio::test]
    async fn resource_version_preconditions_reject_stale_writes_and_serialize_concurrency() {
        let store = Arc::new(Store::in_memory(true));
        let app = || router(store.clone());
        let (status, detail) = get_json_from(app(), "/api/v1/shards/fx-eu-01").await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        let rv1 = detail["resourceVersion"].as_str().unwrap().to_string();
        assert!(!rv1.is_empty());

        let send_upgrade = |rv: String, image: &'static str| {
            let app = app();
            async move {
                let response = app
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri("/api/v1/shards/fx-eu-01/upgrade")
                            .header("content-type", "application/json")
                            .header("if-match", rv)
                            .body(Body::from(
                                json!({
                                    "image": image,
                                    "release": {
                                        "wireVersion": 7,
                                        "snapshotVersion": 11,
                                        "mixedVersionSafe": false
                                    }
                                })
                                .to_string(),
                            ))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let status = response.status();
                let bytes = response.into_body().collect().await.unwrap().to_bytes();
                let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                (status, body)
            }
        };

        let (status, upgraded) = send_upgrade(rv1.clone(), "matchengine-raft@sha256:abc").await;
        assert_eq!(status, StatusCode::OK, "{upgraded}");

        let (status, stale) = send_upgrade(rv1.clone(), "matchengine-raft@sha256:def").await;
        assert_eq!(status, StatusCode::CONFLICT, "{stale}");
        assert_eq!(stale["error"], "resource_version_conflict");

        let (_, detail) = get_json_from(app(), "/api/v1/shards/fx-eu-01").await;
        let rv2 = detail["resourceVersion"].as_str().unwrap().to_string();
        assert_ne!(rv2, rv1);

        let (first, second) = tokio::join!(
            send_upgrade(rv2.clone(), "matchengine-raft@sha256:aaa"),
            send_upgrade(rv2.clone(), "matchengine-raft@sha256:bbb"),
        );
        let mut statuses = [first.0, second.0];
        statuses.sort();
        assert_eq!(
            statuses,
            [StatusCode::OK, StatusCode::CONFLICT],
            "exactly one concurrent preconditioned upgrade must win: {first:?} {second:?}"
        );
    }

    #[tokio::test]
    async fn backup_status_reports_not_configured_for_a_known_shard() {
        let (status, body) = get_json("/api/v1/backup-status").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "backup_status_query");

        let (status, body) = get_json("/api/v1/backup-status?shard=missing").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "shard_not_found");

        let (status, body) = get_json("/api/v1/backup-status?shard=fx-eu-01").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["kind"], "shard");
        assert_eq!(body["name"], "fx-eu-01");
        assert_eq!(body["shard"], "fx-eu-01");
        assert_eq!(body["configured"], false);
        assert_eq!(body["status"], "not-configured");
        assert_eq!(body["ok"], false);
        assert!(
            body["message"]
                .as_str()
                .unwrap()
                .contains("deploy/backup.yaml")
        );
        assert!(body["message"].as_str().unwrap().contains("quickstart"));

        let (status, body) = get_json("/api/v1/backup-status?kind=shard&name=fx-eu-01").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["kind"], "shard");
        assert_eq!(body["name"], "fx-eu-01");

        let (status, body) = get_json("/api/v1/backup-status?kind=shard&name=missing").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(body["error"], "shard_not_found");
        let (status, body) = get_json("/api/v1/backup-status?kind=not-a-kind&name=fx-eu-01").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"], "backup_status_kind");
        let (status, body) =
            get_json("/api/v1/backup-status?kind=shard&name=fx-eu-01&shard=fx-eu-02").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"], "backup_status_query");
    }

    #[tokio::test]
    async fn backup_status_supports_ledgers_and_the_runbook() {
        let store = Arc::new(Store::in_memory(true));
        store
            .mutate(|catalog| {
                use crate::model::{
                    DeliveryLedgerService, LedgerService, OptionLedgerService, PerpLedgerService,
                };
                let spot: LedgerService = serde_json::from_value(json!({
                    "name": "ledger-ha",
                    "namespace": "match-eu-1",
                    "spec": { "cell": "eu-1", "image": "matchengine-ledger:v1" }
                }))
                .unwrap();
                catalog.ledger_services.insert(spot.name.clone(), spot);
                let perp: PerpLedgerService = serde_json::from_value(json!({
                    "name": "perp-btcusdt",
                    "namespace": "match-eu-1",
                    "spec": {
                        "cell": "eu-1",
                        "image": "matchengine-perp-ledger:v1",
                        "spotLedger": "ledger-ha"
                    }
                }))
                .unwrap();
                catalog.perp_ledger_services.insert(perp.name.clone(), perp);
                let options: OptionLedgerService = serde_json::from_value(json!({
                    "name": "options-qqq",
                    "namespace": "match-eu-1",
                    "spec": {
                        "cell": "eu-1",
                        "image": "matchengine-options-ledger:v1",
                        "spotLedger": "ledger-ha"
                    }
                }))
                .unwrap();
                catalog
                    .option_ledger_services
                    .insert(options.name.clone(), options);
                let delivery: DeliveryLedgerService = serde_json::from_value(json!({
                    "name": "delivery-btc",
                    "namespace": "match-eu-1",
                    "spec": {
                        "cell": "eu-1",
                        "image": "matchengine-delivery-ledger:v1",
                        "spotLedger": "ledger-ha",
                        "contracts": [{
                            "symbol": "btcusd-261225",
                            "expiryTs": 1798185600000u64
                        }]
                    }
                }))
                .unwrap();
                catalog
                    .delivery_ledger_services
                    .insert(delivery.name.clone(), delivery);
                Ok(())
            })
            .await
            .unwrap();
        let app = router(store);
        for (kind, name) in [
            ("ledger", "ledger-ha"),
            ("perp-ledger", "perp-btcusdt"),
            ("option-ledger", "options-qqq"),
            ("delivery-ledger", "delivery-btc"),
        ] {
            let (status, body) = get_json_from(
                app.clone(),
                &format!("/api/v1/backup-status?kind={kind}&name={name}"),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{kind}/{name}: {body}");
            assert_eq!(body["kind"], kind);
            assert_eq!(body["name"], name);
            assert_eq!(body["shard"], name);
            assert_eq!(body["configured"], false);
            assert_eq!(body["status"], "not-configured");
            assert_eq!(body["ok"], false);
            assert!(
                body["source"]
                    .as_str()
                    .unwrap()
                    .ends_with(&format!("#{name}")),
                "{body}"
            );
            let message = body["message"].as_str().unwrap();
            assert!(message.contains("deploy/backup.yaml"), "{message}");
            assert!(message.contains("quickstart"), "{message}");
        }
        for (kind, expected) in [
            ("ledger", "ledger_service_not_found"),
            ("perp-ledger", "perp_ledger_service_not_found"),
            ("option-ledger", "option_ledger_service_not_found"),
            ("delivery-ledger", "delivery_ledger_service_not_found"),
        ] {
            let (status, body) = get_json_from(
                app.clone(),
                &format!("/api/v1/backup-status?kind={kind}&name=missing"),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{kind}: {body}");
            assert_eq!(body["error"], expected);
        }

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/backup/runbook")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("text/markdown")
        );
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("backup-status"), "runbook body");

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/backup/runbook?doc=recovery")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            text.to_ascii_lowercase().contains("backup"),
            "recovery guide body"
        );
    }

    #[tokio::test]
    async fn market_data_service_can_be_created_and_listed() {
        let app = app();
        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/market-data-services",
            json!({
                "name": "eu-1-feeds",
                "spec": {
                    "cell": "eu-1",
                    "image": "registry.example.com/matchengine-marketdata@sha256:abc",
                    "replicas": 2,
                    "feedGroups": [{
                        "name": "fx-a",
                        "symbols": ["gbpusd"],
                        "streamBase": 2001
                    }],
                    "transport": {
                        "mode": "multicast",
                        "channel": "aeron:udp?endpoint=239.1.2.11:24001|interface={pod_ip}|ttl=1"
                    }
                }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["marketDataService"]["spec"]["replicas"], 2);
        let (status, body) = get_json_from(app.clone(), "/api/v1/market-data-services").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["items"][0]["name"], "eu-1-feeds");
        assert_eq!(body["items"][0]["namespace"], "match-eu-1");
        assert_eq!(body["items"][0]["sources"][0]["symbol"], "gbpusd");
        assert_eq!(body["items"][0]["sources"][0]["shard"], "fx-eu-01");
        let (_, audit) = get_json_from(app, "/api/v1/audit?limit=50").await;
        assert!(
            audit["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["action"] == "create-market-data"
                    && entry["target"] == "eu-1-feeds"),
            "{audit}"
        );
    }

    #[tokio::test]
    async fn market_data_manifests_render_as_a_kubectl_list() {
        let app = app();
        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/market-data-services",
            json!({
                "name": "btc-marketdata",
                "spec": {
                    "cell": "eu-1",
                    "image": "registry.example.com/matchengine-marketdata@sha256:abc",
                    "replicas": 2,
                    "feedGroups": [{
                        "name": "btc",
                        "symbols": ["btcusdt"],
                        "streamBase": 2001
                    }],
                    "transport": {
                        "mode": "multicast",
                        "channel": "aeron:udp?endpoint=239.1.2.51:24001|interface={pod_ip}|ttl=1"
                    }
                }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = get_json_from(
            app.clone(),
            "/api/v1/market-data-services/btc-marketdata/manifests",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["kind"], "List");
        let kinds: Vec<&str> = body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|object| object["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            [
                "ConfigMap",
                "Deployment",
                "Service",
                "PodDisruptionBudget",
                "NetworkPolicy",
                "HorizontalPodAutoscaler"
            ]
        );
        let (status, body) =
            get_json_from(app, "/api/v1/market-data-services/btc-marketdata").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["endpoint"],
            "ws://btc-marketdata.match-eu-1.svc.cluster.local:8080/ws"
        );
        assert_eq!(
            body["endpoints"]["fast"],
            "ws://btc-marketdata.match-eu-1.svc.cluster.local:8080/ws/<symbol>@<stream>"
        );
        assert!(
            body["endpoints"]["terminal"]
                .as_str()
                .unwrap()
                .contains("/stream?streams=")
        );
    }

    async fn create_btc_market_data(app: axum::Router) {
        let (status, body) = post_json_to(
            app,
            "/api/v1/market-data-services",
            json!({
                "name": "btc-marketdata",
                "spec": {
                    "cell": "eu-1",
                    "image": "registry.example.com/matchengine-marketdata@sha256:abc",
                    "replicas": 2,
                    "feedGroups": [{
                        "name": "btc",
                        "symbols": ["btcusdt"],
                        "streamBase": 2001
                    }],
                    "transport": {
                        "mode": "multicast",
                        "channel": "aeron:udp?endpoint=239.1.2.51:24001|interface={pod_ip}|ttl=1"
                    }
                }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    async fn create_order_system(app: axum::Router) {
        let (status, body) = post_json_to(
            app,
            "/api/v1/order-systems",
            json!({
                "name": "orders",
                "spec": {
                    "cell": "eu-1",
                    "image": "registry.example.com/matchengine-order-system:arm64-v5",
                    "replicas": 1,
                    "targets": [{"symbol": "gbpusd", "label": "GBP/USD"}],
                    "shards": [{"name": "users-0", "userIdMin": 0, "userIdMax": 249}],
                    "ingress": "orders.match-eu-1.example"
                }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    #[tokio::test]
    async fn service_family_update_and_delete_endpoints_validate_confirm_and_audit() {
        let app = app();
        create_btc_market_data(app.clone()).await;
        create_order_system(app.clone()).await;

        async fn send(
            app: Router,
            method: &str,
            uri: &str,
            body: Option<Value>,
        ) -> (StatusCode, Value) {
            let mut builder = Request::builder().method(method).uri(uri);
            if body.is_some() {
                builder = builder.header("content-type", "application/json");
            }
            let response = app
                .oneshot(
                    builder
                        .body(
                            body.map(|value| Body::from(value.to_string()))
                                .unwrap_or_else(Body::empty),
                        )
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            (
                status,
                serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            )
        }

        // Market data: PUT edits the spec, DELETE requires typed confirmation.
        let (_, detail) =
            get_json_from(app.clone(), "/api/v1/market-data-services/btc-marketdata").await;
        let mut spec = detail["marketDataService"]["spec"].clone();
        spec["replicas"] = json!(3);
        let (status, updated) = send(
            app.clone(),
            "PUT",
            "/api/v1/market-data-services/btc-marketdata",
            Some(json!({ "spec": spec })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        assert_eq!(updated["marketDataService"]["spec"]["replicas"], 3);
        let (status, denied) = send(
            app.clone(),
            "DELETE",
            "/api/v1/market-data-services/btc-marketdata",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{denied}");
        assert_eq!(denied["error"], "confirmation_required");
        let (status, deleted) = send(
            app.clone(),
            "DELETE",
            "/api/v1/market-data-services/btc-marketdata?confirm=btc-marketdata",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{deleted}");
        assert_eq!(deleted["deleted"], "btc-marketdata");

        // Order system: PUT updates spec, DELETE removes it.
        let (_, detail) = get_json_from(app.clone(), "/api/v1/order-systems/orders").await;
        let mut system = detail["orderSystem"].clone();
        system["spec"]["ingress"] = json!("orders2.match-eu-1.example");
        let (status, updated) = send(
            app.clone(),
            "PUT",
            "/api/v1/order-systems/orders",
            Some(system),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        assert_eq!(
            updated["orderSystem"]["spec"]["ingress"],
            "orders2.match-eu-1.example"
        );
        let (status, deleted) = send(
            app.clone(),
            "DELETE",
            "/api/v1/order-systems/orders?confirm=orders",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{deleted}");

        // Trading terminal: PUT updates spec, DELETE removes it.
        create_trading_terminal(app.clone()).await;
        let (_, detail) = get_json_from(app.clone(), "/api/v1/trading-terminals/terminal").await;
        let mut terminal = detail["tradingTerminal"].clone();
        terminal["spec"]["replicas"] = json!(2);
        let (status, updated) = send(
            app.clone(),
            "PUT",
            "/api/v1/trading-terminals/terminal",
            Some(terminal),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        assert_eq!(updated["tradingTerminal"]["spec"]["replicas"], 2);
        let (status, deleted) = send(
            app.clone(),
            "DELETE",
            "/api/v1/trading-terminals/terminal?confirm=terminal",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{deleted}");

        // Shard: PUT updates mutable spec fields; a reserved shard can be deleted.
        let (_, detail) = get_json_from(app.clone(), "/api/v1/shards/fx-eu-01").await;
        let mut shard = detail["shard"].clone();
        shard["spec"]["raft"]["snapshot"]["everyMinutes"] = json!(45);
        let (status, updated) =
            send(app.clone(), "PUT", "/api/v1/shards/fx-eu-01", Some(shard)).await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        assert_eq!(
            updated["shard"]["spec"]["raft"]["snapshot"]["everyMinutes"],
            45
        );
        let mut reserved = updated["shard"].clone();
        reserved["name"] = json!("fx-eu-09");
        reserved["spec"]["network"]["httpBasePort"] = json!(21241);
        reserved["status"] = json!({});
        let (status, created) = post_json_to(app.clone(), "/api/v1/shards", reserved).await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let (status, deleted) = send(
            app.clone(),
            "DELETE",
            "/api/v1/shards/fx-eu-09?confirm=fx-eu-09",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{deleted}");
        assert_eq!(deleted["deleted"], "fx-eu-09");

        let (_, audit) = get_json_from(app, "/api/v1/audit?limit=100").await;
        let actions: Vec<&str> = audit["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["action"].as_str())
            .collect();
        for expected in [
            "edit-market-data",
            "delete-market-data",
            "update-order-system",
            "delete-order-system",
            "update-trading-terminal",
            "delete-trading-terminal",
            "update-shard",
        ] {
            assert!(
                actions.contains(&expected),
                "missing audit action {expected}"
            );
        }
    }

    #[tokio::test]
    async fn market_data_upgrade_updates_the_image_and_keeps_the_release() {
        let app = app();
        create_btc_market_data(app.clone()).await;

        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/market-data-services/btc-marketdata/upgrade",
            json!({ "image": "registry.example.com/matchengine-marketdata@sha256:def" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["upgrade"]["changed"], true);
        assert_eq!(
            body["upgrade"]["release"]["wireVersion"],
            serde_json::Value::from(7)
        );
        assert_eq!(body["upgrade"]["sourceShards"][0], "me-btcusdt");

        let (status, detail) =
            get_json_from(app, "/api/v1/market-data-services/btc-marketdata").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            detail["marketDataService"]["spec"]["image"],
            "registry.example.com/matchengine-marketdata@sha256:def"
        );
        assert_eq!(detail["marketDataService"]["status"]["phase"], "Pending");
    }

    #[tokio::test]
    async fn market_data_upgrade_rejects_an_incompatible_wire_version() {
        let app = app();
        create_btc_market_data(app.clone()).await;

        let (status, body) = post_json_to(
            app,
            "/api/v1/market-data-services/btc-marketdata/upgrade",
            json!({
                "image": "registry.example.com/matchengine-marketdata@sha256:def",
                "release": {
                    "wireVersion": 8,
                    "snapshotVersion": 11,
                    "mixedVersionSafe": false
                }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"], "release_incompatible");
    }

    #[tokio::test]
    async fn market_data_image_inventory_uses_the_service_image() {
        let app = app();
        create_btc_market_data(app.clone()).await;

        let (status, body) =
            get_json_from(app, "/api/v1/images?marketDataService=btc-marketdata").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["current"],
            "registry.example.com/matchengine-marketdata@sha256:abc"
        );
        assert_eq!(
            body["repository"],
            "registry.example.com/matchengine-marketdata"
        );
        assert!(body["items"].as_array().unwrap().iter().any(|image| {
            image["current"] == true
                && image["reference"] == "registry.example.com/matchengine-marketdata@sha256:abc"
        }));
        assert!(
            body["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|image| image["repository"] == "registry.example.com/matchengine-marketdata")
        );
    }

    #[tokio::test]
    async fn market_data_edit_updates_spec_and_preserves_image_release_and_status() {
        let app = app();
        create_btc_market_data(app.clone()).await;
        let (status, _) = post_json_to(
            app.clone(),
            "/api/v1/market-data-services/btc-marketdata/upgrade",
            json!({ "image": "registry.example.com/matchengine-marketdata@sha256:def" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (_, detail) =
            get_json_from(app.clone(), "/api/v1/market-data-services/btc-marketdata").await;
        let mut spec = detail["marketDataService"]["spec"].clone();
        spec["replicas"] = json!(3);
        spec["image"] = json!("registry.example.com/matchengine-marketdata@sha256:submitted");
        spec["release"]["wireVersion"] = json!(8);
        let (status, body) = put_json_to(
            app.clone(),
            "/api/v1/market-data-services/btc-marketdata",
            json!({
                "name": "wrong-name",
                "namespace": "other-namespace",
                "spec": spec,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let service = &body["marketDataService"];
        assert_eq!(service["name"], "btc-marketdata");
        assert_eq!(service["namespace"], "match-eu-1");
        assert_eq!(service["spec"]["replicas"], 3);
        assert_eq!(
            service["spec"]["image"],
            "registry.example.com/matchengine-marketdata@sha256:def"
        );
        assert_eq!(service["spec"]["release"]["wireVersion"], 7);
        assert_eq!(
            service["status"]["previousImage"],
            "registry.example.com/matchengine-marketdata@sha256:abc"
        );
        assert_eq!(service["status"]["phase"], "Pending");
    }

    #[tokio::test]
    async fn market_data_edit_rejects_zero_replicas() {
        let app = app();
        create_btc_market_data(app.clone()).await;
        let (_, detail) =
            get_json_from(app.clone(), "/api/v1/market-data-services/btc-marketdata").await;
        let mut spec = detail["marketDataService"]["spec"].clone();
        spec["replicas"] = json!(0);
        let (status, body) = put_json_to(
            app,
            "/api/v1/market-data-services/btc-marketdata",
            json!({ "spec": spec }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"], "invalid_replicas");
    }

    #[tokio::test]
    async fn market_data_scale_updates_replicas_and_bounds() {
        let app = app();
        create_btc_market_data(app.clone()).await;
        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/market-data-services/btc-marketdata/scale",
            json!({ "replicas": 4, "minReplicas": 2, "maxReplicas": 6 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["marketDataService"]["spec"]["replicas"], 4);
        assert_eq!(
            body["marketDataService"]["spec"]["autoscaling"]["minReplicas"],
            2
        );
        assert_eq!(
            body["marketDataService"]["spec"]["autoscaling"]["maxReplicas"],
            6
        );

        for (request, error) in [
            (json!({ "replicas": 0 }), "invalid_replicas"),
            (
                json!({ "replicas": 4, "minReplicas": 0 }),
                "invalid_min_replicas",
            ),
            (
                json!({ "replicas": 4, "minReplicas": 2, "maxReplicas": 3 }),
                "invalid_replica_bounds",
            ),
        ] {
            let (status, body) = post_json_to(
                app.clone(),
                "/api/v1/market-data-services/btc-marketdata/scale",
                request,
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(body["error"], error);
        }
        let (_, detail) = get_json_from(app, "/api/v1/market-data-services/btc-marketdata").await;
        assert_eq!(detail["marketDataService"]["spec"]["replicas"], 4);
    }

    #[tokio::test]
    async fn market_data_scale_allows_zero_when_paused() {
        let app = app();
        create_btc_market_data(app.clone()).await;
        let (_, detail) =
            get_json_from(app.clone(), "/api/v1/market-data-services/btc-marketdata").await;
        let mut spec = detail["marketDataService"]["spec"].clone();
        spec["paused"] = json!(true);
        let (status, body) = put_json_to(
            app.clone(),
            "/api/v1/market-data-services/btc-marketdata",
            json!({ "spec": spec }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let (status, body) = post_json_to(
            app,
            "/api/v1/market-data-services/btc-marketdata/scale",
            json!({ "replicas": 0 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["marketDataService"]["spec"]["replicas"], 0);
    }

    #[tokio::test]
    async fn market_data_upgrade_rollback_is_reversible() {
        let app = app();
        create_btc_market_data(app.clone()).await;
        let (status, _) = post_json_to(
            app.clone(),
            "/api/v1/market-data-services/btc-marketdata/upgrade",
            json!({ "image": "registry.example.com/matchengine-marketdata@sha256:def" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/market-data-services/btc-marketdata/rollback",
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["upgrade"]["image"],
            "registry.example.com/matchengine-marketdata@sha256:abc"
        );
        let (_, detail) =
            get_json_from(app.clone(), "/api/v1/market-data-services/btc-marketdata").await;
        assert_eq!(
            detail["marketDataService"]["spec"]["image"],
            "registry.example.com/matchengine-marketdata@sha256:abc"
        );
        assert_eq!(
            detail["marketDataService"]["status"]["previousImage"],
            "registry.example.com/matchengine-marketdata@sha256:def"
        );

        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/market-data-services/btc-marketdata/rollback",
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["upgrade"]["image"],
            "registry.example.com/matchengine-marketdata@sha256:def"
        );

        let (_, audit) = get_json_from(app, "/api/v1/audit?limit=50").await;
        let rollback = audit["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["action"] == "rollback-market-data")
            .expect("rollback audit entry");
        assert!(
            rollback["detail"].as_str().unwrap().contains("@sha256:def")
                && rollback["detail"].as_str().unwrap().contains("@sha256:abc")
        );
    }

    #[tokio::test]
    async fn market_data_rollback_without_previous_image_is_rejected() {
        let app = app();
        create_btc_market_data(app.clone()).await;
        let (status, body) = post_json_to(
            app,
            "/api/v1/market-data-services/btc-marketdata/rollback",
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"], "previous_image_missing");
    }

    #[tokio::test]
    async fn plans_default_to_live_observations_and_scenarios_stay_secondary() {
        let app = app();
        let (status, live) = get_json("/api/v1/shards/fx-eu-01/plan").await;
        assert_eq!(status, StatusCode::OK, "{live}");
        assert_eq!(live["observationSource"], "live");
        assert_eq!(live["observationOrigin"], "catalog-status");
        assert_eq!(live["live"], true);
        assert!(live["scenario"].is_null());
        assert_eq!(live["observation"]["shard"], "fx-eu-01");
        let live_processes = live["observation"]["processes"].as_array().unwrap();
        assert_eq!(live_processes.len(), 8);
        assert!(
            live_processes
                .iter()
                .all(|process| process["ready"] == false && process["bootstrapped"] == false),
            "{live}"
        );
        assert_ne!(live["plan"]["phase"], "ready");

        let (status, simulated) = get_json("/api/v1/shards/fx-eu-01/plan?scenario=ready").await;
        assert_eq!(status, StatusCode::OK, "{simulated}");
        assert_eq!(simulated["observationSource"], "simulated");
        assert_eq!(simulated["observationOrigin"], "simulated");
        assert_eq!(simulated["scenario"], "ready");
        assert_eq!(simulated["live"], false);
        assert_eq!(simulated["plan"]["phase"], "ready");

        let (status, posted) = post_json_to(
            app.clone(),
            "/api/v1/shards/fx-eu-01/plan",
            serde_json::json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{posted}");
        assert_eq!(posted["observationSource"], "live");
        assert_eq!(posted["observationOrigin"], "catalog-status");

        let catalog = Store::in_memory(true).snapshot();
        let observation =
            crate::reconcile::simulate(&catalog, "fx-eu-01", Scenario::Ready).unwrap();
        let (status, explicit) = post_json_to(
            app,
            "/api/v1/shards/fx-eu-01/plan",
            serde_json::json!({ "observation": observation }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{explicit}");
        assert_eq!(explicit["observationSource"], "explicit");
        assert_eq!(explicit["observationOrigin"], "explicit");
        assert!(explicit["scenario"].is_null());
    }

    #[tokio::test]
    async fn market_data_plan_counts_live_dynamic_symbols() {
        let store = Arc::new(Store::in_memory(true));
        let app = router(store.clone());
        create_btc_market_data(app.clone()).await;
        store
            .mutate(|catalog| {
                let service = catalog
                    .market_data_services
                    .get_mut("btc-marketdata")
                    .unwrap();
                service.spec.discovery.k8s = true;
                service.status = crate::model::MarketDataServiceStatus {
                    phase: crate::model::Phase::Degraded,
                    replicas: 2,
                    ready_replicas: 2,
                    symbols: (0..148)
                        .map(|index| crate::model::MarketDataSymbolStatus {
                            name: format!("sym-{index}"),
                            ready: index < 146,
                            last_frame_age_ms: 1_000,
                            subscribers: 1,
                            ..Default::default()
                        })
                        .collect(),
                    message: "feed not ready".to_string(),
                    ..Default::default()
                };
                Ok(())
            })
            .await
            .unwrap();

        let (status, body) = get_json_from(
            app.clone(),
            "/api/v1/market-data-services/btc-marketdata/plan",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["observationSource"], "live");
        assert_eq!(body["observationOrigin"], "catalog-status");
        assert!(body["scenario"].is_null());
        assert_eq!(
            body["observation"]["symbols"].as_array().unwrap().len(),
            148
        );
        assert_eq!(body["plan"]["phase"], "blocked");
        assert!(
            body["plan"]["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|note| note
                    .as_str()
                    .unwrap_or("")
                    .contains("148 observed live symbols")),
            "{body}"
        );
        let verify = body["plan"]["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["action"] == "verify-feed")
            .unwrap();
        assert!(
            verify["detail"].as_str().unwrap().contains("146/148"),
            "{verify}"
        );

        let (status, simulated) = get_json_from(
            app,
            "/api/v1/market-data-services/btc-marketdata/plan?scenario=ready",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{simulated}");
        assert_eq!(simulated["observationSource"], "simulated");
        assert_eq!(simulated["observationOrigin"], "simulated");
        assert_eq!(
            simulated["observation"]["symbols"]
                .as_array()
                .unwrap()
                .len(),
            148
        );
        assert_eq!(simulated["plan"]["phase"], "ready");
        let verify = simulated["plan"]["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["action"] == "verify-feed")
            .unwrap();
        assert!(
            verify["detail"].as_str().unwrap().contains("148/148"),
            "{verify}"
        );
    }

    #[tokio::test]
    async fn dry_run_shard_upgrade_returns_diffs_without_mutating_state() {
        let store = Arc::new(Store::in_memory(true));
        let app = router(store.clone());
        let before_catalog = serde_json::to_value(store.snapshot()).unwrap();
        let before_audit = store.snapshot().audit.len();
        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/dry-run",
            serde_json::json!({
                "kind": "shard",
                "name": "fx-eu-01",
                "action": "upgrade",
                "image": "registry.example.com/matchengine-raft@sha256:dryrun",
                "release": { "wireVersion": 7, "snapshotVersion": 11, "mixedVersionSafe": false },
                "livePlan": true
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["dryRun"], true);
        assert_eq!(body["applied"], false);
        assert_eq!(body["valid"], true, "{body}");
        assert_eq!(body["changed"], true);
        assert_eq!(
            body["targetImage"],
            "registry.example.com/matchengine-raft@sha256:dryrun"
        );
        let catalog_changes = body["catalogDiff"]["changed"].as_array().unwrap();
        assert_eq!(catalog_changes[0]["entity"], "shards/fx-eu-01");
        assert!(
            catalog_changes[0]["changes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|change| {
                    change["path"] == "spec.image"
                        && change["after"] == "registry.example.com/matchengine-raft@sha256:dryrun"
                })
        );
        let manifest_changes = body["manifestDiff"].as_array().unwrap();
        assert!(
            manifest_changes.iter().any(|change| {
                change["key"] == "StatefulSet/fx-eu-01"
                    && change["action"] == "changed"
                    && change["changes"].as_array().is_some_and(|changes| {
                        changes.iter().any(|item| {
                            item["path"].as_str().is_some_and(|path| {
                                path.contains("containers") && path.ends_with(".image")
                            })
                        })
                    })
            }),
            "{manifest_changes:?}"
        );
        assert!(!body["rendered"].as_array().unwrap().is_empty());
        assert_eq!(body["livePlan"]["observationSource"], "live");
        assert_eq!(body["livePlan"]["observationOrigin"], "catalog-status");
        assert_eq!(
            body["livePlan"]["plan"]["targetImage"],
            "registry.example.com/matchengine-raft@sha256:dryrun"
        );
        let after_catalog = serde_json::to_value(store.snapshot()).unwrap();
        assert_eq!(before_catalog, after_catalog);
        assert_eq!(store.snapshot().audit.len(), before_audit);

        let (status, blocked) = post_json_to(
            app,
            "/api/v1/dry-run",
            serde_json::json!({
                "kind": "shard",
                "name": "fx-eu-01",
                "action": "upgrade",
                "image": "registry.example.com/matchengine-raft@sha256:dryrun",
                "release": { "wireVersion": 8, "snapshotVersion": 11, "mixedVersionSafe": false }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{blocked}");
        assert_eq!(blocked["valid"], false);
        assert!(
            blocked["errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|error| error["code"] == "release_incompatible"),
            "{blocked}"
        );
    }

    #[tokio::test]
    async fn dry_run_market_data_scale_validates_bounds_and_renders_diff() {
        let store = Arc::new(Store::in_memory(true));
        let app = router(store.clone());
        create_btc_market_data(app.clone()).await;
        let before = serde_json::to_value(store.snapshot()).unwrap();
        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/dry-run",
            serde_json::json!({
                "kind": "market-data-service",
                "name": "btc-marketdata",
                "action": "scale",
                "replicas": 3,
                "minReplicas": 1,
                "maxReplicas": 5
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["valid"], true, "{body}");
        assert_eq!(body["afterSpec"]["replicas"], 3);
        assert_eq!(body["afterSpec"]["autoscaling"]["maxReplicas"], 5);
        assert!(
            body["manifestDiff"]
                .as_array()
                .unwrap()
                .iter()
                .any(|change| {
                    change["key"] == "HorizontalPodAutoscaler/btc-marketdata"
                        && change["action"] == "changed"
                }),
            "{body}"
        );
        assert_eq!(before, serde_json::to_value(store.snapshot()).unwrap());

        let (status, invalid) = post_json_to(
            app.clone(),
            "/api/v1/dry-run",
            serde_json::json!({
                "kind": "market-data-service",
                "name": "btc-marketdata",
                "action": "scale",
                "replicas": 4,
                "maxReplicas": 2
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{invalid}");
        assert_eq!(invalid["valid"], false);
        assert!(
            invalid["errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|error| error["code"] == "invalid_replica_bounds"),
            "{invalid}"
        );
        assert_eq!(before, serde_json::to_value(store.snapshot()).unwrap());

        let (status, rollback) = post_json_to(
            app,
            "/api/v1/dry-run",
            serde_json::json!({
                "kind": "market-data-service",
                "name": "btc-marketdata",
                "action": "rollback"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{rollback}");
        assert_eq!(rollback["valid"], false);
        assert!(
            rollback["errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|error| error["code"] == "previous_image_missing"),
            "{rollback}"
        );
        assert_eq!(before, serde_json::to_value(store.snapshot()).unwrap());
    }

    #[tokio::test]
    async fn market_data_plan_get_and_post_return_steps_and_summary() {
        let app = app();
        create_btc_market_data(app.clone()).await;
        let (status, body) = get_json_from(
            app.clone(),
            "/api/v1/market-data-services/btc-marketdata/plan?scenario=behind",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["plan"]["phase"], "upgrading");
        assert!(
            body["plan"]["steps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|step| step["action"] == "roll-deployment")
        );
        assert!(
            body["summary"]
                .as_str()
                .unwrap()
                .contains("roll-deployment")
        );

        let (status, body) = get_json_from(
            app.clone(),
            "/api/v1/market-data-services/btc-marketdata/plan?scenario=fresh",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["plan"]["phase"], "provisioning");
        assert!(
            body["plan"]["steps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|step| step["action"] == "render-manifests")
        );

        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/market-data-services/btc-marketdata/plan",
            json!({
                "observation": {
                    "service": "btc-marketdata",
                    "cell": "eu-1",
                    "image": "registry.example.com/matchengine-marketdata@sha256:abc",
                    "release": { "wireVersion": 7, "snapshotVersion": 11, "mixedVersionSafe": false },
                    "replicas": 2,
                    "readyReplicas": 2,
                    "updatedReplicas": 2,
                    "available": true,
                    "deploymentExists": true,
                    "feedReady": true,
                    "symbols": [{
                        "name": "btcusdt",
                        "ready": true,
                        "feedLag": 1000,
                        "lastFrameAgeMs": 1000,
                        "subscribers": 1,
                        "drops": 0
                    }],
                    "hpaMinReplicas": 1,
                    "hpaMaxReplicas": 0
                },
                "targetImage": "registry.example.com/matchengine-marketdata@sha256:def"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["plan"]["phase"], "upgrading");
        assert_eq!(
            body["plan"]["targetImage"],
            "registry.example.com/matchengine-marketdata@sha256:def"
        );

        let (status, body) = get_json_from(
            app,
            "/api/v1/market-data-services/btc-marketdata/plan?scenario=nope",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"], "market_data_scenario");
    }

    #[tokio::test]
    async fn order_system_can_be_created_rendered_and_upgraded() {
        let app = app();
        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/order-systems",
            json!({
                "name": "orders",
                "spec": {
                    "cell": "eu-1",
                    "image": "matchengine-order-system:arm64",
                    "replicas": 1,
                    "natsUrl": "nats://nats.match-eu-1.svc.cluster.local:4222",
                    "optionsListenKeyBucket": "orders-listenkeys",
                    "autoscaling": {
                        "minReplicas": 1,
                        "maxReplicas": 2,
                        "targetCpuUtilization": 70
                    },
                    "port": 24300,
                    "targets": [
                        {"symbol": "gbpusd", "label": "GBP/USD"},
                        {"symbol": "btcusdt", "label": "BTC/USDT"}
                    ],
                    "shards": [
                        {"name": "users-0", "userIdMin": 0, "userIdMax": 499},
                        {"name": "users-1", "userIdMin": 500, "userIdMax": 999}
                    ],
                    "ingress": "orders.match-eu-1.example"
                }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, manifests) =
            get_json_from(app.clone(), "/api/v1/order-systems/orders/manifests").await;
        assert_eq!(status, StatusCode::OK, "{manifests}");
        let kinds: Vec<&str> = manifests["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|object| object["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            1,
            kinds.iter().filter(|kind| **kind == "Deployment").count()
        );
        assert_eq!(
            1,
            kinds
                .iter()
                .filter(|kind| **kind == "HorizontalPodAutoscaler")
                .count()
        );
        // Base host + one alias per declared shard, all on the single Service.
        assert_eq!(3, kinds.iter().filter(|kind| **kind == "Ingress").count());

        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/order-systems/orders/upgrade",
            json!({"image": "matchengine-order-system:arm64-v2"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["upgrade"]["changed"], true);
        assert_eq!(
            body["upgrade"]["shards"],
            serde_json::json!(["users-0", "users-1"])
        );
        let (status, detail) = get_json_from(app.clone(), "/api/v1/order-systems/orders").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            detail["orderSystem"]["spec"]["image"],
            "matchengine-order-system:arm64-v2"
        );
        let (_, audit) = get_json_from(app.clone(), "/api/v1/audit?limit=50").await;
        let actions: Vec<&str> = audit["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["action"].as_str())
            .collect();
        assert!(actions.contains(&"create-order-system"), "{audit}");
        assert!(actions.contains(&"upgrade-order-system"), "{audit}");
        let (status, noop) = post_json_to(
            app,
            "/api/v1/order-systems/orders/upgrade",
            json!({"image": "matchengine-order-system:arm64-v2"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{noop}");
        assert_eq!(noop["upgrade"]["changed"], false);
    }

    #[tokio::test]
    async fn order_system_can_be_paused_and_started() {
        let app = app();
        create_order_system(app.clone()).await;

        let (status, body) =
            post_json_to(app.clone(), "/api/v1/order-systems/orders/pause", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["paused"], true);
        assert_eq!(body["changed"], true);
        let (status, detail) = get_json_from(app.clone(), "/api/v1/order-systems/orders").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(detail["orderSystem"]["spec"]["paused"], true);

        let (status, body) =
            post_json_to(app.clone(), "/api/v1/order-systems/orders/pause", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["changed"], false);

        let (status, body) =
            post_json_to(app.clone(), "/api/v1/order-systems/orders/start", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["paused"], false);
        assert_eq!(body["changed"], true);
        let (status, detail) = get_json_from(app.clone(), "/api/v1/order-systems/orders").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(detail["orderSystem"]["spec"]["paused"], false);
        let (_, audit) = get_json_from(app, "/api/v1/audit?limit=50").await;
        let actions: Vec<&str> = audit["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["action"].as_str())
            .collect();
        assert_eq!(
            actions
                .iter()
                .filter(|action| **action == "pause-order-system")
                .count(),
            2,
            "{audit}"
        );
        assert!(actions.contains(&"start-order-system"), "{audit}");
    }

    #[tokio::test]
    async fn order_system_image_inventory_uses_the_system_image() {
        let app = app();
        create_order_system(app.clone()).await;

        let (status, body) = get_json_from(app.clone(), "/api/v1/images?orderSystem=orders").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["current"],
            "registry.example.com/matchengine-order-system:arm64-v5"
        );
        assert_eq!(
            body["repository"],
            "registry.example.com/matchengine-order-system"
        );
        assert!(body["items"].as_array().unwrap().iter().any(|image| {
            image["current"] == true
                && image["reference"] == "registry.example.com/matchengine-order-system:arm64-v5"
        }));
        assert!(
            body["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|image| image["repository"] == "registry.example.com/matchengine-order-system")
        );

        let (status, body) = get_json_from(app, "/api/v1/images?orderSystem=nope").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "order_system_not_found");
    }

    async fn create_trading_terminal(app: axum::Router) {
        let (status, body) = post_json_to(
            app,
            "/api/v1/trading-terminals",
            json!({
                "name": "terminal",
                "spec": {
                    "cell": "eu-1",
                    "image": "registry.example.com/matchengine-trading-terminal:arm64-v5",
                    "replicas": 1,
                    "port": 8080,
                    "ingress": "terminal.match-eu-1.example",
                    "mdUpstream": "http://global-marketdata.match-eu-1.svc.cluster.local:24804",
                    "deskUpstream": "http://orders.match-eu-1.svc.cluster.local:24300"
                }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    #[tokio::test]
    async fn trading_terminal_can_be_created_listed_and_described() {
        let app = app();
        create_trading_terminal(app.clone()).await;

        let (status, body) = get_json_from(app.clone(), "/api/v1/trading-terminals").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let item = &body["items"][0];
        assert_eq!(item["name"], "terminal");
        assert_eq!(item["namespace"], "match-eu-1");
        assert_eq!(item["url"], "http://terminal.match-eu-1.example/");
        assert_eq!(
            item["upstreams"]["marketData"],
            "http://global-marketdata.match-eu-1.svc.cluster.local:24804"
        );
        assert_eq!(
            item["upstreams"]["orderDesk"],
            "http://orders.match-eu-1.svc.cluster.local:24300"
        );

        let (status, body) = get_json_from(app.clone(), "/api/v1/trading-terminals/terminal").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["service"], "terminal");
        assert_eq!(body["url"], "http://terminal.match-eu-1.example/");
        assert_eq!(
            body["manifests"]["url"],
            "/api/v1/trading-terminals/terminal/manifests"
        );
        assert!(body["validation"]["errors"].as_array().unwrap().is_empty());

        let (status, body) = get_json_from(app, "/api/v1/catalog").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["counts"]["tradingTerminals"], 1);
    }

    #[tokio::test]
    async fn trading_terminal_create_rejects_invalid_input() {
        let app = app();
        let body = json!({
            "name": "terminal",
            "spec": { "cell": "nope", "image": "terminal:latest", "ingress": "terminal.example" }
        });
        let (status, response) = post_json_to(app.clone(), "/api/v1/trading-terminals", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
        assert_eq!(response["error"], "unknown_cell");

        let body = json!({
            "name": "terminal",
            "spec": { "cell": "eu-1", "image": "", "ingress": "terminal.example" }
        });
        let (status, response) = post_json_to(app.clone(), "/api/v1/trading-terminals", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
        assert_eq!(response["error"], "image_required");

        let body = json!({
            "name": "terminal",
            "spec": { "cell": "eu-1", "image": "terminal:latest", "ingress": "https://terminal.example/" }
        });
        let (status, response) = post_json_to(app.clone(), "/api/v1/trading-terminals", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
        assert_eq!(response["error"], "invalid_ingress");

        let body = json!({
            "name": "terminal",
            "spec": {
                "cell": "eu-1", "image": "terminal:latest", "ingress": "terminal.example",
                "mdUpstream": "not-a-url"
            }
        });
        let (status, response) = post_json_to(app.clone(), "/api/v1/trading-terminals", body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
        assert_eq!(response["error"], "validation_failed");

        create_trading_terminal(app.clone()).await;
        let (status, response) = post_json_to(
            app,
            "/api/v1/trading-terminals",
            json!({
                "name": "terminal",
                "spec": { "cell": "eu-1", "image": "terminal:latest", "ingress": "other.example" }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
        assert_eq!(response["error"], "duplicate_name");
    }

    #[tokio::test]
    async fn trading_terminal_manifests_render_a_stateless_workload() {
        let app = app();
        create_trading_terminal(app.clone()).await;
        let (status, manifests) =
            get_json_from(app, "/api/v1/trading-terminals/terminal/manifests").await;
        assert_eq!(status, StatusCode::OK, "{manifests}");
        assert_eq!(manifests["kind"], "List");
        let kinds: Vec<&str> = manifests["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|object| object["kind"].as_str().unwrap())
            .collect();
        assert!(kinds.contains(&"Deployment"), "{kinds:?}");
        assert!(kinds.contains(&"Service"), "{kinds:?}");
        assert!(kinds.contains(&"Ingress"), "{kinds:?}");
        assert!(kinds.contains(&"HorizontalPodAutoscaler"), "{kinds:?}");
    }

    #[tokio::test]
    async fn trading_terminal_upgrade_rolls_a_stateless_image() {
        let app = app();
        create_trading_terminal(app.clone()).await;

        let (status, error) = post_json_to(
            app.clone(),
            "/api/v1/trading-terminals/terminal/rollback",
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert_eq!(error["error"], "no_previous_image");

        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/trading-terminals/terminal/upgrade",
            json!({ "image": "" }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"], "image_required");

        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/trading-terminals/terminal/upgrade",
            json!({ "image": "registry.example.com/matchengine-trading-terminal:arm64-v6" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["upgrade"]["changed"], true);
        assert_eq!(body["upgrade"]["terminal"], "terminal");
        assert_eq!(
            body["upgrade"]["previousImage"],
            "registry.example.com/matchengine-trading-terminal:arm64-v5"
        );
        assert!(
            body["upgrade"]["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|note| note.as_str().unwrap().contains("stateless"))
        );
        assert!(
            serde_json::to_string(&body["upgrade"]["steps"])
                .unwrap()
                .contains("maxUnavailable: 0")
        );

        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/trading-terminals/terminal/upgrade",
            json!({ "image": "registry.example.com/matchengine-trading-terminal:arm64-v6" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["upgrade"]["changed"], false);

        let (status, detail) =
            get_json_from(app.clone(), "/api/v1/trading-terminals/terminal").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            detail["tradingTerminal"]["spec"]["image"],
            "registry.example.com/matchengine-trading-terminal:arm64-v6"
        );
        assert_eq!(
            detail["tradingTerminal"]["spec"]["previousImage"],
            "registry.example.com/matchengine-trading-terminal:arm64-v5"
        );
        let (status, rolled) = post_json_to(
            app.clone(),
            "/api/v1/trading-terminals/terminal/rollback",
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{rolled}");
        assert_eq!(
            rolled["upgrade"]["image"],
            "registry.example.com/matchengine-trading-terminal:arm64-v5"
        );
        assert_eq!(
            rolled["upgrade"]["previousImage"],
            "registry.example.com/matchengine-trading-terminal:arm64-v6"
        );
        let (_, detail) = get_json_from(app.clone(), "/api/v1/trading-terminals/terminal").await;
        assert_eq!(
            detail["tradingTerminal"]["spec"]["image"],
            "registry.example.com/matchengine-trading-terminal:arm64-v5"
        );
        let (_, audit) = get_json_from(app, "/api/v1/audit?limit=50").await;
        let actions: Vec<&str> = audit["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["action"].as_str())
            .collect();
        assert!(actions.contains(&"create-trading-terminal"), "{audit}");
        assert!(actions.contains(&"rollback-trading-terminal"), "{audit}");
        assert_eq!(
            actions
                .iter()
                .filter(|action| **action == "upgrade-trading-terminal")
                .count(),
            2,
            "{audit}"
        );
    }

    #[tokio::test]
    async fn trading_terminal_image_inventory_uses_the_terminal_image() {
        let app = app();
        create_trading_terminal(app.clone()).await;

        let (status, body) =
            get_json_from(app.clone(), "/api/v1/images?tradingTerminal=terminal").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["current"],
            "registry.example.com/matchengine-trading-terminal:arm64-v5"
        );
        assert_eq!(
            body["repository"],
            "registry.example.com/matchengine-trading-terminal"
        );
        assert!(body["items"].as_array().unwrap().iter().any(|image| {
            image["current"] == true
                && image["reference"]
                    == "registry.example.com/matchengine-trading-terminal:arm64-v5"
        }));

        let (status, body) = get_json_from(app, "/api/v1/images?tradingTerminal=nope").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "trading_terminal_not_found");
    }

    #[tokio::test]
    async fn shard_list_reports_pod_totals() {
        let (status, body) = get_json("/api/v1/shards").await;
        assert_eq!(status, StatusCode::OK);
        let items = body["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        let packed = items
            .iter()
            .find(|i| i["name"] == "fx-eu-01")
            .expect("packed shard");
        assert_eq!(packed["processes"], 2);
        assert_eq!(packed["perPod"]["cpuRequest"], "500m");
        assert_eq!(packed["perPod"]["memoryRequest"], "1Gi");
        let reserved = items
            .iter()
            .find(|i| i["name"] == "fx-eu-02")
            .expect("reserved shard");
        assert_eq!(reserved["processes"], 0);
        assert_eq!(reserved["freeSlots"], 4);
        assert_eq!(reserved["phase"], "Reserved");
        let dedicated = items
            .iter()
            .find(|i| i["name"] == "me-btcusdt")
            .expect("dedicated shard");
        assert_eq!(dedicated["processes"], 1);
    }

    #[tokio::test]
    async fn images_endpoint_marks_the_current_catalog_image() {
        let (status, body) = get_json("/api/v1/images?shard=fx-eu-01").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["current"], crate::DEFAULT_IMAGE);
        assert_eq!(body["repository"], "registry.example.com/matchengine-raft");
        let items = body["items"].as_array().unwrap();
        let current = items
            .iter()
            .find(|item| item["current"] == true)
            .expect("current image is listed");
        assert_eq!(current["reference"], crate::DEFAULT_IMAGE);
        assert_eq!(current["tag"], "1.4.0-nonroot");
        assert_eq!(current["runningHere"], false);
    }

    #[tokio::test]
    async fn images_endpoint_rejects_an_unknown_shard() {
        let (status, body) = get_json("/api/v1/images?shard=nope").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "shard_not_found");
    }

    #[tokio::test]
    async fn upgrade_shard_endpoint_updates_image_and_release() {
        let app = app();
        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/shards/fx-eu-01/upgrade",
            json!({
                "image": "matchengine-raft@sha256:abc",
                "release": {
                    "wireVersion": 7,
                    "snapshotVersion": 11,
                    "mixedVersionSafe": false
                }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["upgrade"]["changed"], true);
        let (status, detail) = get_json_from(app, "/api/v1/shards/fx-eu-01").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            detail["shard"]["spec"]["image"],
            "matchengine-raft@sha256:abc"
        );
        assert_eq!(detail["shard"]["spec"]["release"]["wireVersion"], 7);
    }

    #[tokio::test]
    async fn shard_pause_and_resume_endpoints_toggle_paused_and_audit() {
        let store = Arc::new(Store::in_memory(true));
        store
            .mutate(|catalog| {
                // An unrelated invalid shard must not block pausing/resuming
                // the healthy shard.
                catalog.shards.get_mut("fx-eu-02").unwrap().spec.replicas = 1;
                Ok(())
            })
            .await
            .unwrap();
        let app = router(store.clone());
        let (status, body) =
            post_json_to(app.clone(), "/api/v1/shards/fx-eu-01/pause", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["shard"], "fx-eu-01");
        assert_eq!(body["paused"], true);
        assert_eq!(body["changed"], true);
        assert!(store.snapshot().shards["fx-eu-01"].spec.paused);

        let (status, again) =
            post_json_to(app.clone(), "/api/v1/shards/fx-eu-01/pause", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{again}");
        assert_eq!(again["changed"], false);

        let (status, resumed) =
            post_json_to(app.clone(), "/api/v1/shards/fx-eu-01/resume", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{resumed}");
        assert_eq!(resumed["paused"], false);
        assert_eq!(resumed["changed"], true);
        assert!(!store.snapshot().shards["fx-eu-01"].spec.paused);

        let (status, missing) =
            post_json_to(app.clone(), "/api/v1/shards/nope/pause", json!({})).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
        assert_eq!(missing["error"], "shard_not_found");

        let (_, audit) = get_json_from(app, "/api/v1/audit?limit=100").await;
        let actions: Vec<&str> = audit["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["action"].as_str())
            .collect();
        assert!(actions.contains(&"pause-shard"), "{audit}");
        assert!(actions.contains(&"resume-shard"), "{audit}");
    }

    #[tokio::test]
    async fn shard_detail_scopes_validation_to_the_shard() {
        let (status, body) = get_json("/api/v1/shards/fx-eu-01").await;
        assert_eq!(status, StatusCode::OK);
        let scoped = body["shardValidation"]["warnings"].as_array().unwrap();
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0]["object"], "fx-eu-01");
        // The full catalog report is still returned for callers that need cross-shard issues.
        let full = body["validation"]["warnings"].as_array().unwrap();
        assert_eq!(full.len(), 3);
        assert!(full.iter().any(|w| w["object"] == "me-btcusdt"));
        assert!(full.iter().any(|w| w["object"] == "fx-eu-02"));
    }

    #[tokio::test]
    async fn shard_detail_includes_engine_console_links() {
        // Without status there is no live leader; simulation is explicit via `?scenario=`.
        let (status, body) = get_json("/api/v1/shards/fx-eu-01").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["observationSource"], "live");
        assert!(body["scenario"].is_null());
        let live = body["engineConsoles"].as_array().unwrap();
        assert_eq!(live.len(), 2);
        assert!(
            live.iter()
                .all(|c| c["leader"] == false && c["pod"] == 0 && c["source"] == "live")
        );

        let (status, body) = get_json("/api/v1/shards/fx-eu-01?scenario=ready").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["observationSource"], "simulated");
        assert_eq!(body["scenario"], "ready");
        let consoles = body["engineConsoles"].as_array().unwrap();
        assert_eq!(consoles.len(), 2);
        let eurusd = consoles.iter().find(|c| c["symbol"] == "eurusd").unwrap();
        assert_eq!(eurusd["pod"], 0);
        assert_eq!(eurusd["podName"], "fx-eu-01-0");
        assert_eq!(eurusd["leader"], true);
        assert_eq!(eurusd["source"], "simulated");
        assert_eq!(
            eurusd["url"],
            "http://fx-eu-01-0.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001/console/"
        );
        assert_eq!(
            eurusd["proxyUrl"],
            "/api/v1/shards/fx-eu-01/processes/eurusd/pods/0/console/"
        );
        let gbpusd = consoles.iter().find(|c| c["symbol"] == "gbpusd").unwrap();
        assert_eq!(
            gbpusd["url"],
            "http://fx-eu-01-0.fx-eu-01-headless.match-eu-1.svc.cluster.local:21002/console/"
        );
        assert_eq!(
            gbpusd["proxyUrl"],
            "/api/v1/shards/fx-eu-01/processes/gbpusd/pods/0/console/"
        );

        // Before bootstrap there is no leader; the link still points at a deterministic pod.
        let (status, body) = get_json("/api/v1/shards/fx-eu-01?scenario=fresh").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["observationSource"], "simulated");
        let consoles = body["engineConsoles"].as_array().unwrap();
        assert!(
            consoles
                .iter()
                .all(|c| c["leader"] == false && c["pod"] == 0)
        );
    }

    #[tokio::test]
    async fn shard_detail_console_pod_matches_cr_status_leader() {
        let store = Arc::new(Store::in_memory(true));
        store
            .mutate(|catalog| {
                catalog.shards.get_mut("fx-eu-01").unwrap().status.symbols =
                    vec![ShardSymbolStatus {
                        name: "eurusd".to_string(),
                        deployment_ref: "eurusd-g1".to_string(),
                        generation: 1,
                        slot: 0,
                        http_port: 21001,
                        leader_pod: Some("fx-eu-01-2".to_string()),
                        leader_addr: Some(
                            "fx-eu-01-2.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001"
                                .to_string(),
                        ),
                        ready: true,
                        applied_index: Some(42),
                        lag: Some(0),
                        config_hash: "cfg-eurusd".to_string(),
                    }];
                // A conflicting deployment status must not override status.symbols.
                catalog
                    .deployments
                    .get_mut("eurusd-g1")
                    .unwrap()
                    .status
                    .leader_pod = Some("fx-eu-01-1".to_string());
                catalog
                    .deployments
                    .get_mut("gbpusd-g1")
                    .unwrap()
                    .status
                    .leader_pod = Some("fx-eu-01-3".to_string());
                catalog
                    .deployments
                    .get_mut("gbpusd-g1")
                    .unwrap()
                    .status
                    .leader_addr = Some(
                    "fx-eu-01-3.fx-eu-01-headless.match-eu-1.svc.cluster.local:21002".to_string(),
                );
                catalog
                    .deployments
                    .get_mut("gbpusd-g1")
                    .unwrap()
                    .status
                    .ready = true;
                Ok(())
            })
            .await
            .unwrap();
        let app = router(store);
        let (status, body) = get_json_from(app.clone(), "/api/v1/shards/fx-eu-01").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["observationSource"], "live");
        assert!(body["scenario"].is_null());

        let consoles = body["engineConsoles"].as_array().unwrap();
        let eurusd = consoles.iter().find(|c| c["symbol"] == "eurusd").unwrap();
        assert_eq!(eurusd["pod"], 2);
        assert_eq!(eurusd["podName"], "fx-eu-01-2");
        assert_eq!(eurusd["leader"], true);
        assert_eq!(eurusd["ready"], true);
        assert_eq!(eurusd["source"], "live");
        assert_eq!(
            eurusd["leaderAddr"],
            "fx-eu-01-2.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001"
        );
        assert_eq!(
            eurusd["url"],
            "http://fx-eu-01-2.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001/console/"
        );
        assert_eq!(
            eurusd["proxyUrl"],
            "/api/v1/shards/fx-eu-01/processes/eurusd/pods/2/console/"
        );
        let gbpusd = consoles.iter().find(|c| c["symbol"] == "gbpusd").unwrap();
        assert_eq!(gbpusd["pod"], 3);
        assert_eq!(gbpusd["podName"], "fx-eu-01-3");
        assert_eq!(gbpusd["leader"], true);
        assert_eq!(
            gbpusd["proxyUrl"],
            "/api/v1/shards/fx-eu-01/processes/gbpusd/pods/3/console/"
        );
        let processes = body["observation"]["processes"].as_array().unwrap();
        let leaders: Vec<&Value> = processes
            .iter()
            .filter(|process| process["leader"] == true)
            .collect();
        assert_eq!(leaders.len(), 2);
        let eurusd_row = leaders.iter().find(|p| p["symbol"] == "eurusd").unwrap();
        assert_eq!(eurusd_row["pod"], 2);
        assert_eq!(eurusd_row["ready"], true);
        assert_eq!(eurusd_row["configHash"], "cfg-eurusd");
        assert_eq!(eurusd_row["appliedIndex"], 42);
        let gbpusd_row = leaders.iter().find(|p| p["symbol"] == "gbpusd").unwrap();
        assert_eq!(gbpusd_row["pod"], 3);
        assert_eq!(gbpusd_row["ready"], true);

        // Explicit simulation stays opt-in in the same store.
        let (status, demo) = get_json_from(app, "/api/v1/shards/fx-eu-01?scenario=fresh").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(demo["observationSource"], "simulated");
        assert_eq!(demo["scenario"], "fresh");
        assert!(
            demo["engineConsoles"]
                .as_array()
                .unwrap()
                .iter()
                .all(|c| c["leader"] == false && c["pod"] == 0 && c["source"] == "simulated")
        );
    }

    #[tokio::test]
    async fn shard_detail_leader_falls_back_to_route_status_address() {
        let store = Arc::new(Store::in_memory(true));
        store
            .mutate(|catalog| {
                catalog.routes.get_mut("eurusd").unwrap().status.leader_addr = Some(
                    "fx-eu-01-1.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001".to_string(),
                );
                Ok(())
            })
            .await
            .unwrap();
        let (_, body) = get_json_from(router(store), "/api/v1/shards/fx-eu-01").await;
        assert_eq!(body["observationSource"], "live");
        let eurusd = body["engineConsoles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["symbol"] == "eurusd")
            .unwrap();
        assert_eq!(eurusd["pod"], 1);
        assert_eq!(eurusd["podName"], "fx-eu-01-1");
        assert_eq!(eurusd["leader"], true);
        assert_eq!(
            eurusd["leaderAddr"],
            "fx-eu-01-1.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001"
        );
        let leader = body["observation"]["processes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|process| process["symbol"] == "eurusd" && process["leader"] == true)
            .unwrap();
        assert_eq!(leader["pod"], 1);
    }

    #[tokio::test]
    async fn console_proxy_rejects_unknown_processes_and_pods() {
        let (status, body) =
            get_json("/api/v1/shards/fx-eu-01/processes/nope/pods/0/console/").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "process_not_found");
        let (status, body) =
            get_json("/api/v1/shards/fx-eu-01/processes/eurusd/pods/9/console/").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "pod_out_of_range");
        let (status, body) = get_json("/api/v1/shards/nope/processes/eurusd/pods/0/console/").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "shard_not_found");
    }

    #[tokio::test]
    async fn console_proxy_rejects_disabled_processes() {
        let store = Arc::new(Store::in_memory(true));
        let app = router(store);
        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/symbols/eurusd/shutdown",
            json!({ "allowRestart": true }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = get_json_from(
            app,
            "/api/v1/shards/fx-eu-01/processes/eurusd/pods/0/console/",
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"], "process_disabled");
    }

    #[test]
    fn console_paths_are_allowlisted() {
        assert_eq!(console_upstream_path("").unwrap(), "/console/");
        assert_eq!(
            console_upstream_path("app.css").unwrap(),
            "/console/app.css"
        );
        assert_eq!(console_upstream_path("app.js").unwrap(), "/console/app.js");
        assert_eq!(
            console_upstream_path("api/node").unwrap(),
            "/console/api/node"
        );
        assert_eq!(
            console_upstream_path("api/actions/transfer-leader").unwrap(),
            "/console/api/actions/transfer-leader"
        );
        assert_eq!(console_upstream_path("health").unwrap(), "/health");
        assert_eq!(console_upstream_path("events").unwrap(), "/events");
        for rejected in [
            "init",
            "api/unknown",
            "api/actions/unknown",
            "../init",
            "api/../../init",
            "api/%2e%2e/init",
            "api\\..\\init",
        ] {
            assert!(
                console_upstream_path(rejected).is_err(),
                "{rejected} should be rejected"
            );
        }
    }

    #[test]
    fn ledger_console_paths_are_allowlisted() {
        assert_eq!(ledger_console_upstream_path("").unwrap(), "/console/");
        for path in [
            "app.css",
            "app.js",
            "api/summary",
            "api/lookup",
            "api/node",
            "api/cluster",
            "api/ledger",
            "api/ledger/order",
            "api/actions",
            "api/actions/transfer-leader",
            "api/actions/snapshot",
            "api/actions/purge-log",
            "api/ledger/rebind",
            "api/ledger/cancel-intent",
            "api/ledger/target-status",
            "api/ledger/prune-quarantined",
        ] {
            assert_eq!(
                ledger_console_upstream_path(path).unwrap(),
                format!("/console/{path}")
            );
        }
        for rejected in [
            "metrics",
            "api/unknown",
            "api/actions/elect",
            "../console",
            "api/../../console",
            "api/%2e%2e/console",
            "api\\..\\console",
        ] {
            assert!(
                ledger_console_upstream_path(rejected).is_err(),
                "{rejected} should be rejected"
            );
        }
    }

    #[tokio::test]
    async fn ledger_console_proxy_rejects_unknown_services() {
        let app = app();
        for (path, family) in [
            (
                "/api/v1/ledger-services/nope/console/",
                "ledger_service_not_found",
            ),
            (
                "/api/v1/perp-ledger-services/nope/console/",
                "ledger_service_not_found",
            ),
            (
                "/api/v1/option-ledger-services/nope/console/",
                "ledger_service_not_found",
            ),
        ] {
            let (status, body) = get_json_from(app.clone(), path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{family}: {body}");
            assert_eq!(body["error"], family);
        }
    }

    #[test]
    fn console_assets_are_rewritten_onto_the_proxy_prefix() {
        let base = "/api/v1/shards/fx-eu-01/processes/eurusd/pods/2/console";
        let html = br#"<link href="/console/app.css"><script src="/console/app.js"></script><a href="/health">health</a>"#;
        let rewritten = String::from_utf8(rewrite_console_body(html, base)).unwrap();
        assert_eq!(
            rewritten,
            format!(
                r#"<link href="{base}/app.css"><script src="{base}/app.js"></script><a href="{base}/health">health</a>"#
            )
        );
        let js = br#"fetch("/console/api/node"); fetch("/console/api/cluster"); fetch("/events"); fetch('/console/api/lookup?key=1'); fetch(`/console/api/ledger/order?${params.toString()}`); fetch("api/summary"); fetch('./api/foo'); fetch("/health");"#;
        let rewritten = String::from_utf8(rewrite_console_body(js, base)).unwrap();
        assert_eq!(
            rewritten,
            format!(
                r#"fetch("{base}/api/node"); fetch("{base}/api/cluster"); fetch("{base}/events"); fetch('{base}/api/lookup?key=1'); fetch(`{base}/api/ledger/order?${{params.toString()}}`); fetch("{base}/api/summary"); fetch('{base}/api/foo'); fetch("{base}/health");"#
            )
        );
        assert!(!rewritten.contains("\"/console/"));
        assert!(!rewritten.contains("'/console/"));
        assert!(!rewritten.contains("`/console/"));
    }

    const SPOT_CONSOLE_HTML: &str = include_str!("../../ledger/web/console/index.html");
    const SPOT_CONSOLE_JS: &str = include_str!("../../ledger/web/console/app.js");
    const LITE_CONSOLE_HTML: &str = include_str!("../../ledger/web/console-lite/index.html");
    const LITE_CONSOLE_JS: &str = include_str!("../../ledger/web/console-lite/app.js");

    async fn mock_console_echo(request: axum::extract::Request) -> Json<Value> {
        let method = request.method().to_string();
        let path = request.uri().path().to_string();
        let query = request.uri().query().unwrap_or("").to_string();
        let action = request
            .headers()
            .get("x-console-action")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string();
        let body = axum::body::to_bytes(request.into_body(), 1024 * 1024)
            .await
            .unwrap_or_default();
        Json(json!({
            "mock": true,
            "method": method,
            "path": path,
            "query": query,
            "xConsoleAction": action,
            "body": String::from_utf8_lossy(&body),
        }))
    }

    async fn spawn_mock_console(html: &'static str, js: &'static str) -> std::net::SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app =
            Router::new()
                .route(
                    "/console/",
                    get(move || async move {
                        ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], html)
                    }),
                )
                .route(
                    "/console/app.js",
                    get(move || async move {
                        (
                            [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                            js,
                        )
                    }),
                )
                .route("/console/app.css", get(|| async { "/* mock */" }))
                .route("/health", get(|| async { "ok\n" }))
                .fallback(any(mock_console_echo));
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        addr
    }

    async fn request_text(
        app: Router,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (StatusCode, String) {
        let mut builder = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let response = app
            .oneshot(builder.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn store_with_console_services() -> Arc<Store> {
        let store = Arc::new(Store::in_memory(true));
        store
            .mutate(|catalog| {
                use crate::model::{LedgerService, OptionLedgerService, PerpLedgerService};
                let spot: LedgerService = serde_json::from_value(json!({
                    "name": "ledger-ha",
                    "namespace": "match-eu-1",
                    "spec": {
                        "cell": "eu-1",
                        "image": "matchengine-ledger:arm64-v40",
                        "replicas": 3,
                        "storage": { "className": "local-path", "size": "1Gi" },
                        "apiPort": 7100,
                        "instancePrefix": "ledger",
                        "targets": [],
                        "workers": { "ingestor": false, "dispatcher": false }
                    }
                }))
                .unwrap();
                catalog.ledger_services.insert(spot.name.clone(), spot);
                let perp: PerpLedgerService = serde_json::from_value(json!({
                    "name": "perp-btcusdt",
                    "namespace": "match-eu-1",
                    "spec": {
                        "cell": "eu-1",
                        "image": "matchengine-perp-ledger:mvp-v1",
                        "replicas": 1,
                        "storage": { "className": "local-path", "size": "1Gi" },
                        "apiPort": 7200,
                        "instancePrefix": "perp",
                        "spotLedger": "ledger-ha",
                        "escrowUser": 18446744073709551615u64,
                        "asset": "USDT",
                        "walSync": false,
                        "markets": [{
                            "symbol": "btcusdt",
                            "target": 1,
                            "instrument": 1,
                            "maxLeverage": 20,
                            "takerFee": "0.0004"
                        }],
                        "workers": {
                            "dispatcher": true,
                            "ingestor": true,
                            "bridge": true,
                            "pollMs": 100,
                            "pageLimit": 128,
                            "startAtOldest": true
                        }
                    }
                }))
                .unwrap();
                catalog.perp_ledger_services.insert(perp.name.clone(), perp);
                let options: OptionLedgerService = serde_json::from_value(json!({
                    "name": "options-qqq",
                    "namespace": "match-eu-1",
                    "spec": {
                        "cell": "eu-1",
                        "image": "matchengine-options-ledger:v1",
                        "replicas": 1,
                        "storage": { "className": "local-path", "size": "1Gi" },
                        "apiPort": 7400,
                        "instancePrefix": "options",
                        "spotLedger": "ledger-ha",
                        "escrowUser": 18446744073709551615u64,
                        "asset": "USD",
                        "walSync": false,
                        "riskPolicy": "qqq-policy",
                        "contracts": [{
                            "contract": 1,
                            "target": 31,
                            "series": "qqq-261225-500-c",
                            "engineId": 1
                        }],
                        "workers": {
                            "dispatcher": true,
                            "ingestor": true,
                            "bridge": true,
                            "expiry": true,
                            "risk": true,
                            "pollMs": 100,
                            "pageLimit": 128,
                            "riskIntervalMs": 1000,
                            "riskMaxDecisions": 8
                        }
                    }
                }))
                .unwrap();
                catalog
                    .option_ledger_services
                    .insert(options.name.clone(), options);
                Ok(())
            })
            .await
            .unwrap();
        store
    }

    async fn console_proxy_for(upstream: std::net::SocketAddr) -> Router {
        let store = store_with_console_services().await;
        router_with_options(
            store,
            ConsoleOptions {
                host: None,
                ledger_host: Some("127.0.0.1".to_string()),
                ledger_port: Some(upstream.port()),
            },
        )
    }

    #[tokio::test]
    async fn console_proxy_rewrites_spot_console_urls_and_forwards_order_search() {
        let upstream = spawn_mock_console(SPOT_CONSOLE_HTML, SPOT_CONSOLE_JS).await;
        let app = console_proxy_for(upstream).await;
        let base = "/api/v1/ledger-services/ledger-ha/console";

        for suffix in ["", "/"] {
            let (status, html) =
                request_text(app.clone(), "GET", &format!("{base}{suffix}"), &[], "").await;
            assert_eq!(status, StatusCode::OK, "{html}");
            assert!(
                html.contains(&format!(r#"href="{base}/app.css""#)),
                "{html}"
            );
            assert!(html.contains(&format!(r#"src="{base}/app.js""#)), "{html}");
        }

        let (status, js) =
            request_text(app.clone(), "GET", &format!("{base}/app.js"), &[], "").await;
        assert_eq!(status, StatusCode::OK);
        for needle in [
            format!(r#"fetchJSON("{base}/api/node")"#),
            format!(r#"fetchJSON("{base}/api/cluster")"#),
            format!(r#"fetchJSON("{base}/api/ledger")"#),
            format!(r#"fetchJSON("{base}/api/actions")"#),
            format!(r#"fetchJSON(`{base}/api/ledger/order?${{params.toString()}}`)"#),
            format!(r#""{base}/api/ledger/rebind""#),
            format!(r#""{base}/api/actions/transfer-leader""#),
        ] {
            assert!(js.contains(&needle), "missing {needle} in rewritten app.js");
        }
        for raw in ["\"/console/", "'/console/", "`/console/"] {
            assert!(!js.contains(raw), "unrewritten URL prefix {raw}");
        }

        // The URL form used by the Orders tab search now reaches the upstream
        // console through the manager proxy with its query intact.
        let (status, search) = get_json_from(
            app.clone(),
            &format!("{base}/api/ledger/order?target=1&sequence=131694"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{search}");
        assert_eq!(search["path"], "/console/api/ledger/order");
        assert_eq!(search["query"], "target=1&sequence=131694");
        assert_eq!(search["method"], "GET");

        for path in [
            "api/node",
            "api/cluster",
            "api/ledger",
            "api/actions",
            "api/ledger/order?target=1&sequence=7",
        ] {
            let (status, body) = get_json_from(app.clone(), &format!("{base}/{path}")).await;
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
            assert_eq!(
                body["path"].as_str().unwrap(),
                format!("/console/{}", path.split('?').next().unwrap())
            );
            assert_eq!(body["method"], "GET");
        }
        for path in [
            "api/actions/transfer-leader",
            "api/actions/snapshot",
            "api/actions/purge-log",
            "api/ledger/rebind",
            "api/ledger/cancel-intent",
            "api/ledger/target-status",
            "api/ledger/prune-quarantined",
        ] {
            let (status, text) = request_text(
                app.clone(),
                "POST",
                &format!("{base}/{path}"),
                &[
                    ("content-type", "application/json"),
                    ("x-console-action", "1"),
                ],
                "{}",
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{path}: {text}");
            let body: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(body["path"].as_str().unwrap(), format!("/console/{path}"));
            assert_eq!(body["method"], "POST");
            assert_eq!(body["xConsoleAction"], "1");
            assert_eq!(body["body"], "{}");
        }
        let (status, health) = request_text(app, "GET", &format!("{base}/health"), &[], "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(health, "ok\n");
    }

    #[tokio::test]
    async fn console_proxy_rewrites_lite_console_urls_and_forwards_lookup_for_perp_and_options() {
        let upstream = spawn_mock_console(LITE_CONSOLE_HTML, LITE_CONSOLE_JS).await;
        for base in [
            "/api/v1/perp-ledger-services/perp-btcusdt/console",
            "/api/v1/option-ledger-services/options-qqq/console",
        ] {
            let app = console_proxy_for(upstream).await;
            let (status, html) =
                request_text(app.clone(), "GET", &format!("{base}/"), &[], "").await;
            assert_eq!(status, StatusCode::OK, "{html}");
            assert!(
                html.contains(&format!(r#"href="{base}/app.css""#)),
                "{html}"
            );
            assert!(html.contains(&format!(r#"src="{base}/app.js""#)), "{html}");

            let (status, js) =
                request_text(app.clone(), "GET", &format!("{base}/app.js"), &[], "").await;
            assert_eq!(status, StatusCode::OK);
            assert!(
                js.contains(&format!(r#"fetchJSON("{base}/api/summary")"#)),
                "summary URL not rewritten for {base}"
            );
            assert!(
                js.contains(&format!(
                    r#"fetchJSON(`{base}/api/lookup?key=${{encodeURIComponent(key)}}`)"#
                )),
                "lookup URL not rewritten for {base}"
            );
            for raw in ["\"/console/", "'/console/", "`/console/"] {
                assert!(!js.contains(raw), "unrewritten URL prefix {raw} for {base}");
            }

            let (status, summary) =
                get_json_from(app.clone(), &format!("{base}/api/summary")).await;
            assert_eq!(status, StatusCode::OK, "{summary}");
            assert_eq!(summary["path"], "/console/api/summary");
            assert_eq!(summary["method"], "GET");

            for (encoded, raw) in [
                ("order%3A1", "order:1"),
                ("positions%3A1", "positions:1"),
                ("account%3A1%3AUSD", "account:1:USD"),
            ] {
                let (status, lookup) =
                    get_json_from(app.clone(), &format!("{base}/api/lookup?key={encoded}")).await;
                assert_eq!(status, StatusCode::OK, "{raw}: {lookup}");
                assert_eq!(lookup["path"], "/console/api/lookup");
                assert_eq!(lookup["query"].as_str().unwrap(), format!("key={encoded}"));
            }
        }
    }

    #[tokio::test]
    async fn manifests_render_as_a_kubectl_list() {
        let (status, body) = get_json("/api/v1/shards/fx-eu-01/manifests?profile=local").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["kind"], "List");
        assert_eq!(body["items"].as_array().unwrap().len(), 6);
        let sts = body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["kind"] == "StatefulSet")
            .unwrap();
        assert_eq!(
            sts["spec"]["volumeClaimTemplates"][0]["spec"]["storageClassName"],
            "local-path"
        );
        assert!(
            sts["spec"]["template"]["spec"]["affinity"]["podAntiAffinity"]
                .get("requiredDuringSchedulingIgnoredDuringExecution")
                .is_none()
        );
    }

    #[tokio::test]
    async fn manifests_reject_unknown_profile() {
        let (status, body) = get_json("/api/v1/shards/fx-eu-01/manifests?profile=minikube").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "profile");
    }

    #[tokio::test]
    async fn fresh_plan_lists_bootstrap_steps() {
        let (status, body) = get_json("/api/v1/shards/fx-eu-01/plan?scenario=fresh").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["plan"]["phase"], "bootstrap");
        let steps = body["plan"]["steps"].as_array().unwrap();
        assert_eq!(steps.len(), 2);
        assert!(steps.iter().all(|s| s["action"] == "init-cluster"));
        assert_eq!(steps[0]["voters"].as_array().unwrap().len(), 4);
    }

    #[tokio::test]
    async fn get_plan_honours_target_release() {
        let (status, body) = get_json(
            "/api/v1/shards/fx-eu-01/plan?scenario=upgrade&wire_version=8&snapshot_version=11&mixed_version_safe=false",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["plan"]["phase"], "upgrading");
        assert_eq!(body["plan"]["steps"][0]["action"], "pause-traffic");
    }

    #[tokio::test]
    async fn explicit_observation_drives_upgrade_strategy() {
        let catalog = Store::in_memory(true).snapshot();
        let mut observation =
            crate::reconcile::simulate(&catalog, "fx-eu-01", Scenario::Upgrade).unwrap();
        observation.last_backup_at = None;
        let (status, body) = post_json(
            "/api/v1/shards/fx-eu-01/plan",
            json!({
                "observation": observation,
                "targetRelease": { "wireVersion": 8, "snapshotVersion": 11, "mixedVersionSafe": false }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["plan"]["phase"], "blocked");
        assert_eq!(body["plan"]["steps"][0]["action"], "backup");
    }

    #[tokio::test]
    async fn symbol_detail_contains_shard_and_validation() {
        let (status, body) = get_json("/api/v1/symbols").await;
        assert_eq!(status, StatusCode::OK);
        let items = body["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        let btc = items
            .iter()
            .find(|i| i["symbol"]["name"] == "btcusdt")
            .unwrap();
        assert_eq!(btc["shard"], "me-btcusdt");
        assert_eq!(btc["shardClass"], "Dedicated");
        assert_eq!(btc["validation"]["errors"].as_array().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn list_endpoints_support_search_filter_grouping_and_paging() {
        let (status, body) = get_json("/api/v1/symbols?family=spot&limit=1&offset=1").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["total"], 3);
        assert_eq!(body["limit"], 1);
        assert_eq!(body["offset"], 1);
        assert_eq!(body["items"].as_array().unwrap().len(), 1);
        assert_eq!(body["hasMore"], true);
        assert_eq!(body["nextOffset"], 2);
        assert_eq!(body["groups"]["family"]["spot"], 3);
        assert_eq!(body["items"][0]["family"], "spot");

        let (status, body) = get_json("/api/v1/symbols?q=btc&family=spot").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["total"], 1);
        assert_eq!(body["items"][0]["name"], "btcusdt");

        let (status, body) = get_json("/api/v1/shards?q=fx&limit=1").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["total"], 2);
        assert_eq!(body["items"].as_array().unwrap().len(), 1);

        let (status, body) = get_json("/api/v1/search?q=btc&limit=5").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body["total"].as_u64().unwrap() >= 2);
        assert!(
            body["hits"]
                .as_array()
                .unwrap()
                .iter()
                .any(|hit| hit["kind"] == "symbol" && hit["name"] == "btcusdt")
        );
        assert!(
            body["hits"]
                .as_array()
                .unwrap()
                .iter()
                .any(|hit| hit["kind"] == "shard" && hit["name"] == "me-btcusdt")
        );
    }

    #[tokio::test]
    async fn option_ledger_contracts_endpoint_filters_groups_and_pages() {
        let store = Arc::new(Store::in_memory(true));
        store
            .mutate(|catalog| {
                let service: crate::model::OptionLedgerService =
                    serde_json::from_value(json!({
                        "name": "options-qqq",
                        "namespace": "match-eu-1",
                        "spec": {
                            "cell": "eu-1",
                            "image": "matchengine-options-ledger:v1",
                            "spotLedger": "spot-ledger",
                            "contracts": [
                                { "contract": 1, "target": 31, "series": "qqq-261218-500-c", "engineId": 1 },
                                { "contract": 2, "target": 32, "series": "qqq-261225-500-c", "engineId": 2 },
                                { "contract": 3, "target": 33, "series": "qqq-261225-550-c", "engineId": 3 }
                            ]
                        },
                        "status": {
                            "phase": "Ready",
                            "listings": [
                                { "contract": 1, "target": 31, "series": "qqq-261218-500-c", "phase": "Settled", "expiryTs": 1797000000000_u64, "message": "settled" },
                                { "contract": 2, "target": 32, "series": "qqq-261225-500-c", "phase": "Trading", "expiryTs": 1797600000000_u64, "message": "trading" },
                                { "contract": 3, "target": 33, "series": "qqq-261225-550-c", "phase": "Trading", "expiryTs": 1797600000000_u64, "message": "trading" }
                            ],
                            "chain": {
                                "revision": 4,
                                "totalContracts": 3,
                                "readyContracts": 2,
                                "expiries": []
                            }
                        }
                    }))
                    .unwrap();
                catalog
                    .option_ledger_services
                    .insert(service.name.clone(), service);
                Ok(())
            })
            .await
            .unwrap();
        let app = router(store);

        let (status, body) = get_json_from(
            app.clone(),
            "/api/v1/option-ledger-services/options-qqq/contracts",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["total"], 3);
        assert_eq!(body["groups"].as_array().unwrap().len(), 2);
        assert_eq!(body["chain"]["revision"], 4);
        assert_eq!(body["items"][0]["phase"], "Settled");

        let (status, body) = get_json_from(
            app.clone(),
            "/api/v1/option-ledger-services/options-qqq/contracts?expiry=qqq-261225&limit=1",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["total"], 2);
        assert_eq!(body["items"].as_array().unwrap().len(), 1);
        assert_eq!(body["hasMore"], true);
        assert_eq!(body["groups"].as_array().unwrap().len(), 1);
        assert_eq!(body["groups"][0]["count"], 2);

        let (status, body) = get_json_from(
            app.clone(),
            "/api/v1/option-ledger-services/options-qqq/contracts?phase=Settled&q=500",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["total"], 1);
        assert_eq!(body["items"][0]["contract"], 1);
    }

    #[tokio::test]
    async fn unknown_shard_is_404() {
        let (status, body) = get_json("/api/v1/shards/nope/manifests").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "shard_not_found");
    }

    #[tokio::test]
    async fn invalid_bundle_is_rejected_with_issues() {
        let catalog = Store::in_memory(true).snapshot();
        let mut bundle = crate::bundle::demo_bundles().remove(0);
        bundle.deployments[0].spec.placement.http_port = 21999;
        let (status, body) =
            post_json("/api/v1/bundles", serde_json::to_value(&bundle).unwrap()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            body["issues"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["code"] == "port_convention"),
            "{body}"
        );
        assert!(catalog.shards.contains_key("fx-eu-01"));
    }

    #[tokio::test]
    async fn simulate_writes_route_status() {
        let (status, body) =
            post_json("/api/v1/shards/fx-eu-01/simulate?scenario=ready", json!({})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["routes"].as_array().unwrap().len(), 2);
        assert!(
            body["observation"]["processes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|p| p["bootstrapped"] == true)
        );
    }

    #[tokio::test]
    async fn audit_records_upserts() {
        let store = Arc::new(Store::in_memory(true));
        let app = router(store.clone());
        let bundle = crate::bundle::demo_bundles().remove(0);
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/bundles")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&bundle).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let response = router(store.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/v1/audit?limit=10")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(
            body["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["action"] == "upsert-bundle")
        );
    }

    #[tokio::test]
    async fn request_ids_are_echoed_in_errors_and_audit() {
        let store = Arc::new(Store::in_memory(true));
        let app = || router(store.clone());

        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/health")
                    .header("x-request-id", "trace-health-1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get("x-request-id").unwrap(),
            "trace-health-1"
        );

        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let generated = response
            .headers()
            .get("x-request-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(generated.starts_with("req-"));
        assert!(request_id::valid(&generated));

        // An invalid inbound ID is replaced rather than reflected.
        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/health")
                    .header("x-request-id", "bad id with spaces")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let replacement = response
            .headers()
            .get("x-request-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_ne!(replacement, "bad id with spaces");
        assert!(replacement.starts_with("req-"));

        // Error envelopes carry the same ID as the response header.
        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/backup-status")
                    .header("x-request-id", "trace-error-1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response.headers().get("x-request-id").unwrap(),
            "trace-error-1"
        );
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["requestId"], "trace-error-1");

        // A mutation records the active request ID in the audit entry.
        let bundle = crate::bundle::demo_bundles().remove(0);
        let response = app()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/bundles")
                    .header("content-type", "application/json")
                    .header("x-request-id", "trace-audit-1")
                    .body(Body::from(serde_json::to_vec(&bundle).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let (_, audit) = get_json_from(app(), "/api/v1/audit?limit=10").await;
        assert!(
            audit["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["action"] == "upsert-bundle"
                    && entry["requestId"] == "trace-audit-1")
        );
    }

    #[tokio::test]
    async fn framework_rejections_use_the_json_error_envelope() {
        let store = Arc::new(Store::in_memory(true));
        let app = || router(store.clone());

        // Unknown API route -> 404 envelope with request ID.
        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/does-not-exist")
                    .header("x-request-id", "trace-404")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(response.headers().get("x-request-id").unwrap(), "trace-404");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"], "not_found");
        assert_eq!(body["requestId"], "trace-404");
        assert!(
            body["message"]
                .as_str()
                .unwrap()
                .contains("/api/v1/does-not-exist")
        );

        // Wrong method -> 405 envelope.
        let response = app()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/api/v1/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"], "method_not_allowed");
        assert!(body["requestId"].as_str().unwrap().starts_with("req-"));

        // Malformed JSON body -> 400 envelope.
        let response = app()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/shards")
                    .header("content-type", "application/json")
                    .header("x-request-id", "trace-json")
                    .body(Body::from("{"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"], "bad_request");
        assert_eq!(body["requestId"], "trace-json");
        assert!(
            body["message"]
                .as_str()
                .unwrap()
                .to_lowercase()
                .contains("json")
        );

        // Wrong Content-Type -> 415 envelope.
        let response = app()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/shards")
                    .header("content-type", "text/plain")
                    .body(Body::from("not json"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"], "unsupported_media_type");

        // Query extractor rejection -> 400 envelope.
        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/audit?limit=not-a-number")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"], "bad_request");
        assert!(body["requestId"].as_str().unwrap().starts_with("req-"));
    }

    #[tokio::test]
    async fn create_symbol_endpoint_places_on_a_reserved_shard() {
        let store = Arc::new(Store::in_memory(true));
        let app = router(store.clone());
        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/symbols",
            json!({ "symbol": symbol_body("usdjpy", 10), "shard": "fx-eu-02" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["placement"]["shard"], "fx-eu-02");
        assert_eq!(body["placement"]["slot"], 0);
        assert_eq!(body["placement"]["httpPort"], 21041);
        assert_eq!(body["placement"]["deployment"]["name"], "usdjpy-g1");
        assert_eq!(
            body["placement"]["route"]["spec"]["activeDeploymentRef"],
            "usdjpy-g1"
        );
        assert_eq!(store.snapshot().shard_processes("fx-eu-02"), 1);

        let (status, detail) = get_json_from(app, "/api/v1/shards/fx-eu-02").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(detail["deployments"].as_array().unwrap().len(), 1);
        assert_eq!(
            detail["deployments"][0]["spec"]["placement"]["httpPort"],
            21041
        );
    }

    #[tokio::test]
    async fn update_symbol_market_hours_validates_and_persists_calendar() {
        let store = Arc::new(Store::in_memory(true));
        let app = router(store.clone());
        let body = json!({
            "marketHours": {
                "timezone": "America/New_York",
                "weekdays": ["Mon", "Tue", "Wed", "Thu", "Fri"],
                "openTime": "09:30",
                "closeTime": "16:00",
                "holidays": ["2026-12-25"],
                "earlyCloses": [{"date": "2026-11-27", "closeTime": "13:00"}]
            }
        });
        let (status, response) =
            put_json_to(app.clone(), "/api/v1/symbols/eurusd/market-hours", body).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(
            response["symbol"]["spec"]["marketHours"]["timezone"],
            "America/New_York"
        );
        assert_eq!(
            store
                .snapshot()
                .symbols
                .get("eurusd")
                .unwrap()
                .spec
                .market_hours
                .as_ref()
                .unwrap()
                .open_time,
            "09:30"
        );

        let (status, response) = put_json_to(
            app.clone(),
            "/api/v1/symbols/eurusd/market-hours",
            json!({"marketHours": {"timezone": "Europe/London"}}),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
        assert!(
            response.to_string().contains("market_hours_timezone"),
            "{response}"
        );
        assert_eq!(
            store
                .snapshot()
                .symbols
                .get("eurusd")
                .unwrap()
                .spec
                .market_hours
                .as_ref()
                .unwrap()
                .timezone,
            "America/New_York",
            "a rejected edit must not mutate the catalog"
        );

        let (status, response) = put_json_to(
            app,
            "/api/v1/symbols/eurusd/market-hours",
            json!({"marketHours": null}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert!(
            store
                .snapshot()
                .symbols
                .get("eurusd")
                .unwrap()
                .spec
                .market_hours
                .is_none()
        );
    }

    #[tokio::test]
    async fn create_symbol_endpoint_rejects_a_full_shard() {
        let (status, body) = post_json(
            "/api/v1/symbols",
            json!({ "symbol": symbol_body("usdjpy", 10), "shard": "me-btcusdt" }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"], "shard_full");
    }

    #[tokio::test]
    async fn create_empty_shard_endpoint_reserves_capacity() {
        let mut shard = crate::store::demo_catalog().shards["fx-eu-02"].clone();
        shard.name = "fx-eu-03".to_string();
        shard.spec.network.http_base_port = 21061;
        shard.status = Default::default();
        let (status, body) =
            post_json("/api/v1/shards", serde_json::to_value(shard).unwrap()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["shard"]["name"], "fx-eu-03");
        assert_eq!(body["shard"]["status"]["phase"], "Reserved");
        assert_eq!(body["shard"]["spec"]["network"]["httpBasePort"], 21061);
    }

    #[tokio::test]
    async fn migrate_endpoint_creates_a_shadow_plan() {
        let (status, body) = post_json(
            "/api/v1/symbols/eurusd/migrate",
            json!({ "targetShard": "fx-eu-02" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let migration = &body["migration"];
        assert_eq!(migration["sourceShard"], "fx-eu-01");
        assert_eq!(migration["targetShard"], "fx-eu-02");
        assert_eq!(migration["targetDeployment"], "eurusd-shadow");
        assert_eq!(migration["targetSlot"], 0);
        assert_eq!(migration["targetHttpPort"], 21041);
        let steps = migration["steps"].as_array().unwrap();
        assert!(steps.iter().any(|step| step["action"] == "cutover-route"));
        assert!(steps.iter().any(|step| step["action"] == "rollback"));
    }

    #[tokio::test]
    async fn create_symbol_endpoint_requires_opt_in_for_container_restarts() {
        let (status, body) = post_json(
            "/api/v1/symbols",
            json!({ "symbol": symbol_body("usdjpy", 10), "shard": "fx-eu-01" }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"], "restart_required");

        let (status, body) = post_json(
            "/api/v1/symbols",
            json!({
                "symbol": symbol_body("usdjpy", 10),
                "shard": "fx-eu-01",
                "allowRestart": true,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["placement"]["shard"], "fx-eu-01");
        assert_eq!(body["placement"]["slot"], 2);
        assert_eq!(body["placement"]["httpPort"], 21003);
    }

    #[tokio::test]
    async fn shutdown_endpoint_guards_containers_and_retains_the_slot() {
        let store = Arc::new(Store::in_memory(true));
        let app = router(store.clone());
        let (status, body) =
            post_json_to(app.clone(), "/api/v1/symbols/eurusd/shutdown", json!({})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"], "restart_required");
        assert_eq!(
            store.snapshot().deployments["eurusd-g1"].spec.desired_state,
            DeploymentState::Active
        );

        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/symbols/eurusd/shutdown",
            json!({ "allowRestart": true }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let shutdown = &body["shutdown"];
        assert_eq!(shutdown["mode"], "containers");
        assert_eq!(shutdown["zeroImpact"], false);
        assert!(
            shutdown["steps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|step| step["action"] == "rolling-remove")
        );

        let (status, detail) = get_json_from(app.clone(), "/api/v1/shards/fx-eu-01").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(detail["deployments"].as_array().unwrap().len(), 2);
        assert_eq!(detail["activeProcesses"], 1);
        assert_eq!(detail["disabledProcesses"], 1);
        assert_eq!(detail["engineConsoles"].as_array().unwrap().len(), 1);
        // The disabled record still owns slot 0, so free capacity does not grow.
        assert_eq!(detail["freeSlots"], 18);
        assert_eq!(detail["deployments"][0]["spec"]["desiredState"], "Disabled");

        let (status, list) = get_json_from(app.clone(), "/api/v1/shards").await;
        assert_eq!(status, StatusCode::OK);
        let shard = list["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == "fx-eu-01")
            .unwrap();
        assert_eq!(shard["processes"], 1);
        assert_eq!(shard["disabledProcesses"], 1);
        assert_eq!(shard["freeSlots"], 18);
        assert_eq!(shard["symbols"], json!(["gbpusd"]));

        let (status, manifests) =
            get_json_from(app, "/api/v1/shards/fx-eu-01/manifests?profile=local").await;
        assert_eq!(status, StatusCode::OK);
        let items = manifests["items"].as_array().unwrap();
        let config = items
            .iter()
            .find(|item| item["kind"] == "ConfigMap")
            .unwrap();
        let processes = config["data"]["processes.json"].as_str().unwrap();
        assert!(processes.contains("gbpusd"));
        assert!(!processes.contains("eurusd"));
    }

    #[tokio::test]
    async fn shutdown_endpoint_marks_a_supervisor_child_disabled_without_restart() {
        let mut bundle = crate::bundle::demo_bundles().remove(0);
        bundle.shard.name = "fx-sup-01".to_string();
        bundle.shard.spec.network.http_base_port = 21101;
        bundle.shard.spec.packing.mode = crate::model::PackingMode::Supervisor;
        for (index, deployment) in bundle.deployments.iter_mut().enumerate() {
            deployment.spec.shard_ref = "fx-sup-01".to_string();
            deployment.spec.placement.http_port = 21101 + index as u16;
        }

        let store = Arc::new(Store::in_memory(false));
        let app = router(store.clone());
        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/bundles",
            serde_json::to_value(&bundle).unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let (status, body) =
            post_json_to(app.clone(), "/api/v1/symbols/eurusd/shutdown", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let shutdown = &body["shutdown"];
        assert_eq!(shutdown["mode"], "supervisor");
        assert_eq!(shutdown["zeroImpact"], true);
        assert!(
            shutdown["steps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|step| step["action"] == "stop-process")
        );

        let (status, detail) = get_json_from(app.clone(), "/api/v1/shards/fx-sup-01").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(detail["activeProcesses"], 1);
        assert_eq!(detail["disabledProcesses"], 1);
        assert_eq!(detail["freeSlots"], 18);
        assert_eq!(detail["deployments"][0]["spec"]["desiredState"], "Disabled");

        let (status, plan) =
            get_json_from(app.clone(), "/api/v1/shards/fx-sup-01/plan?scenario=ready").await;
        assert_eq!(status, StatusCode::OK);
        let targets: Vec<&str> = plan["plan"]["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|step| step["target"].as_str().unwrap())
            .collect();
        assert!(!targets.contains(&"eurusd"), "{plan}");
    }

    #[tokio::test]
    async fn start_endpoint_reactivates_a_supervisor_child_from_retained_state() {
        let mut bundle = crate::bundle::demo_bundles().remove(0);
        bundle.shard.name = "fx-sup-01".to_string();
        bundle.shard.spec.network.http_base_port = 21101;
        bundle.shard.spec.packing.mode = crate::model::PackingMode::Supervisor;
        for (index, deployment) in bundle.deployments.iter_mut().enumerate() {
            deployment.spec.shard_ref = "fx-sup-01".to_string();
            deployment.spec.placement.http_port = 21101 + index as u16;
        }

        let store = Arc::new(Store::in_memory(false));
        let app = router(store.clone());
        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/bundles",
            serde_json::to_value(&bundle).unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) =
            post_json_to(app.clone(), "/api/v1/symbols/eurusd/shutdown", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let (status, body) =
            post_json_to(app.clone(), "/api/v1/symbols/eurusd/start", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let start = &body["start"];
        assert_eq!(start["mode"], "supervisor");
        assert_eq!(start["zeroImpact"], true);
        assert!(
            start["steps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|step| step["action"] == "start-process")
        );

        let (status, detail) = get_json_from(app.clone(), "/api/v1/shards/fx-sup-01").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(detail["activeProcesses"], 2);
        assert_eq!(detail["disabledProcesses"], 0);
        assert_eq!(detail["engineConsoles"].as_array().unwrap().len(), 2);
        assert_eq!(detail["deployments"][0]["spec"]["desiredState"], "Active");
        assert_eq!(detail["routes"][0]["spec"]["state"], "Active");

        let (status, manifests) =
            get_json_from(app, "/api/v1/shards/fx-sup-01/manifests?profile=local").await;
        assert_eq!(status, StatusCode::OK);
        let config = manifests["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["kind"] == "ConfigMap")
            .unwrap();
        let processes = config["data"]["processes.json"].as_str().unwrap();
        assert!(processes.contains("eurusd"), "{processes}");
        assert!(processes.contains("gbpusd"), "{processes}");
    }

    #[tokio::test]
    async fn start_endpoint_keeps_the_containers_restart_guard() {
        let store = Arc::new(Store::in_memory(true));
        let app = router(store.clone());
        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/symbols/eurusd/shutdown",
            json!({ "allowRestart": true }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let (status, body) =
            post_json_to(app.clone(), "/api/v1/symbols/eurusd/start", json!({})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"], "restart_required");

        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/symbols/eurusd/start",
            json!({ "allowRestart": true }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["start"]["mode"], "containers");
        assert_eq!(body["start"]["zeroImpact"], false);
        assert!(
            body["start"]["steps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|step| step["action"] == "rolling-add")
        );

        let (status, body) =
            post_json_to(app.clone(), "/api/v1/symbols/eurusd/start", json!({})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"], "already_active");

        let (status, detail) = get_json_from(app, "/api/v1/shards/fx-eu-01").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(detail["activeProcesses"], 2);
        assert_eq!(detail["disabledProcesses"], 0);
    }

    #[tokio::test]
    async fn drop_endpoint_defaults_to_retaining_storage() {
        let store = Arc::new(Store::in_memory(true));
        store
            .mutate(|catalog| {
                catalog
                    .shards
                    .get_mut("fx-eu-02")
                    .unwrap()
                    .spec
                    .packing
                    .mode = crate::model::PackingMode::Supervisor;
                Ok(())
            })
            .await
            .unwrap();
        let app = router(store);
        let (status, manifest) = get_json_from(
            app.clone(),
            "/api/v1/shards/fx-eu-02/manifests?profile=local",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{manifest}");
        let kinds: Vec<&str> = manifest["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            vec!["ConfigMap", "PodDisruptionBudget", "NetworkPolicy"]
        );

        let (status, body) =
            post_json_to(app.clone(), "/api/v1/shards/fx-eu-02/drop", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let drop = &body["drop"];
        assert_eq!(drop["shard"], "fx-eu-02");
        assert_eq!(drop["retainStorage"], true);
        assert_eq!(drop["mode"], "reserved");
        assert_eq!(drop["removedDeployments"].as_array().unwrap().len(), 0);
        assert!(
            drop["pvcs"].as_array().unwrap().is_empty(),
            "reserved drop must not report materialized PVCs: {drop}"
        );
        assert!(
            !drop["steps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|step| matches!(
                    step["action"].as_str(),
                    Some("keep-storage" | "delete-storage" | "prune-workload")
                )),
            "reserved drop must not emit workload/storage steps: {drop}"
        );

        let (status, list) = get_json_from(app.clone(), "/api/v1/shards").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["items"].as_array().unwrap().len(), 2);
        let (status, body) = get_json_from(app, "/api/v1/shards/fx-eu-02").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "shard_not_found");
    }

    #[tokio::test]
    async fn drop_endpoint_rejects_a_shard_with_active_engines() {
        let store = Arc::new(Store::in_memory(true));
        let app = router(store);
        let (status, body) =
            post_json_to(app.clone(), "/api/v1/shards/fx-eu-01/drop", json!({})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"], "shard_not_idle");
        assert!(body["message"].as_str().unwrap().contains("eurusd"));
        let (status, _) = get_json_from(app, "/api/v1/shards/fx-eu-01").await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn drop_endpoint_reports_the_pvcs_for_each_storage_choice() {
        let store = Arc::new(Store::in_memory(true));
        let app = router(store);
        let (status, body) =
            post_json_to(app.clone(), "/api/v1/symbols/btcusdt/shutdown", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/shards/me-btcusdt/drop",
            json!({ "retainStorage": false }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let drop = &body["drop"];
        assert_eq!(drop["retainStorage"], false);
        assert_eq!(drop["mode"], "containers");
        assert_eq!(drop["pvcs"].as_array().unwrap().len(), 4);
        assert!(
            drop["steps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|step| step["action"] == "delete-storage")
        );
        assert!(
            drop["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|note| note.as_str().unwrap().contains("irreversible"))
        );

        let (status, symbols) = get_json_from(app, "/api/v1/symbols").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            symbols["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["symbol"]["name"] != "btcusdt")
        );
    }

    #[tokio::test]
    async fn all_disabled_processes_render_no_workload() {
        let store = Arc::new(Store::in_memory(true));
        let app = router(store.clone());
        for (symbol, allow_restart) in [("eurusd", true), ("gbpusd", false)] {
            let (status, body) = post_json_to(
                app.clone(),
                &format!("/api/v1/symbols/{symbol}/shutdown"),
                json!({ "allowRestart": allow_restart }),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        let (status, manifest) =
            get_json_from(app, "/api/v1/shards/fx-eu-01/manifests?profile=local").await;
        assert_eq!(status, StatusCode::OK);
        let kinds: Vec<&str> = manifest["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["kind"].as_str().unwrap())
            .collect();
        assert!(!kinds.contains(&"StatefulSet"), "{kinds:?}");
        assert!(!kinds.contains(&"Service"), "{kinds:?}");
        assert!(kinds.contains(&"ConfigMap"), "{kinds:?}");
    }

    #[test]
    fn quantity_formatting() {
        assert_eq!(format_cpu(500), "500m");
        assert_eq!(format_cpu(2000), "2");
        assert_eq!(format_bytes(1024 * 1024), "1Mi");
        assert_eq!(format_bytes(1536), "1536");
    }

    #[tokio::test]
    async fn ledger_service_can_be_created_scaled_rendered_and_upgraded() {
        let app = app();
        let body = json!({
            "name": "ledger-ha",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-ledger:arm64-v10",
                "replicas": 3,
                "storage": { "className": "local-path", "size": "1Gi" },
                "apiPort": 7100,
                "instancePrefix": "ledger",
                "targets": [{
                    "target": 11,
                    "engineAddr": "me-btcusdt-leader.match-eu-1.svc.cluster.local:21001",
                    "engineId": 0,
                    "startAtTail": true
                }],
                "workers": { "ingestor": true, "dispatcher": true }
            }
        });
        let (status, created) = post_json_to(app.clone(), "/api/v1/ledger-services", body).await;
        assert_eq!(status, StatusCode::OK, "{created}");
        assert_eq!(created["ledgerService"]["spec"]["replicas"], 3);

        let (status, list) = get_json_from(app.clone(), "/api/v1/ledger-services").await;
        assert_eq!(status, StatusCode::OK, "{list}");
        assert_eq!(list["items"].as_array().unwrap().len(), 1);

        let (status, detail) =
            get_json_from(app.clone(), "/api/v1/ledger-services/ledger-ha").await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        assert_eq!(
            detail["urls"]["api"],
            "ledger-ha.match-eu-1.svc.cluster.local:7100"
        );
        assert_eq!(
            detail["urls"]["console"],
            "/api/v1/ledger-services/ledger-ha/console/"
        );

        let (status, manifests) =
            get_json_from(app.clone(), "/api/v1/ledger-services/ledger-ha/manifests").await;
        assert_eq!(status, StatusCode::OK, "{manifests}");
        let kinds: Vec<&str> = manifests["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["kind"].as_str().unwrap())
            .collect();
        assert!(kinds.contains(&"StatefulSet"), "{kinds:?}");
        assert!(kinds.contains(&"Deployment"), "{kinds:?}");

        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/ledger-services/ledger-ha/scale",
            json!({ "replicas": 3 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["changed"], false);

        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/ledger-services/ledger-ha/scale",
            json!({ "replicas": 5 }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"], "ledger_membership_manual");

        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/ledger-services/ledger-ha/scale",
            json!({ "replicas": 4 }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

        let (status, error) = post_json_to(
            app.clone(),
            "/api/v1/ledger-services/ledger-ha/rollback",
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert_eq!(error["error"], "no_previous_image");

        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/ledger-services/ledger-ha/upgrade",
            json!({ "image": "matchengine-ledger:arm64-v11" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["previousImage"], "matchengine-ledger:arm64-v10");
        let (status, noop) = post_json_to(
            app.clone(),
            "/api/v1/ledger-services/ledger-ha/upgrade",
            json!({ "image": "matchengine-ledger:arm64-v11" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{noop}");
        assert_eq!(noop["changed"], false);
        let (_, detail) = get_json_from(app.clone(), "/api/v1/ledger-services/ledger-ha").await;
        assert_eq!(
            detail["ledgerService"]["spec"]["image"],
            "matchengine-ledger:arm64-v11"
        );
        assert_eq!(
            detail["ledgerService"]["status"]["previousImage"],
            "matchengine-ledger:arm64-v10"
        );
        let (status, rolled) = post_json_to(
            app.clone(),
            "/api/v1/ledger-services/ledger-ha/rollback",
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{rolled}");
        assert_eq!(rolled["image"], "matchengine-ledger:arm64-v10");
        assert_eq!(rolled["previousImage"], "matchengine-ledger:arm64-v11");
        let (_, detail) = get_json_from(app.clone(), "/api/v1/ledger-services/ledger-ha").await;
        assert_eq!(
            detail["ledgerService"]["spec"]["image"],
            "matchengine-ledger:arm64-v10"
        );
        let (_, audit) = get_json_from(app, "/api/v1/audit?limit=50").await;
        let actions: Vec<&str> = audit["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["action"].as_str())
            .collect();
        assert!(actions.contains(&"create-ledger-service"), "{audit}");
        assert!(actions.contains(&"scale-ledger-service"), "{audit}");
        assert!(actions.contains(&"rollback-ledger-service"), "{audit}");
        assert_eq!(
            actions
                .iter()
                .filter(|action| **action == "upgrade-ledger-service")
                .count(),
            2,
            "{audit}"
        );
        let created = audit["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["action"] == "create-ledger-service")
            .unwrap();
        assert_eq!(
            created["diff"]["added"][0]["entity"],
            "ledgerServices/ledger-ha"
        );
    }

    #[tokio::test]
    async fn option_ledger_plan_previews_the_daily_chain_without_writes() {
        let store = Arc::new(Store::in_memory(true));
        store
            .mutate(|catalog| {
                let spot: crate::model::LedgerService = serde_json::from_value(json!({
                    "name": "ledger-ha",
                    "namespace": "match-eu-1",
                    "spec": {
                        "cell": "eu-1",
                        "image": "matchengine-ledger:v1",
                        "replicas": 3,
                        "storage": { "className": "local-path", "size": "1Gi" },
                        "apiPort": 7100,
                        "instancePrefix": "ledger",
                        "targets": [],
                        "workers": { "ingestor": false, "dispatcher": false }
                    }
                }))
                .unwrap();
                catalog.ledger_services.insert(spot.name.clone(), spot);
                let shard: crate::model::SymbolShard = serde_json::from_value(json!({
                    "name": "qqq-options",
                    "namespace": "match-eu-1",
                    "spec": {
                        "cell": "eu-1",
                        "image": "matchengine-raft:v1",
                        "packing": { "mode": "supervisor", "maxProcessesPerPod": 100 }
                    }
                }))
                .unwrap();
                catalog.shards.insert(shard.name.clone(), shard);
                Ok(())
            })
            .await
            .unwrap();
        let app = router(store.clone());
        let body = json!({
            "name": "options-daily",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-options-ledger:v1",
                "replicas": 1,
                "storage": { "className": "local-path", "size": "1Gi" },
                "apiPort": 7400,
                "instancePrefix": "options",
                "spotLedger": "ledger-ha",
                "asset": "USD",
                "listing": {
                    "enabled": true,
                    "dryRun": true,
                    "cadence": "daily",
                    "timezone": "America/New_York",
                    "underlying": "qqq",
                    "session": {
                        "openTime": "09:30",
                        "expiryTime": "16:00",
                        "liveExpiries": 2
                    },
                    "strike": {
                        "anchor": "live_index",
                        "spacing": "10",
                        "eachSide": 4,
                        "minStrikes": 1,
                        "maxStrikes": 41
                    },
                    "placement": {
                        "shard": "qqq-options",
                        "firstContractId": 100000000,
                        "contractIdBlock": 4096
                    }
                }
            }
        });
        let (status, created) =
            post_json_to(app.clone(), "/api/v1/option-ledger-services", body).await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let before_expiries = store.snapshot().option_expiries.len();
        let before_series = store.snapshot().option_series.len();

        let plan_url = "/api/v1/option-ledger-services/options-daily/plan?nowMs=1797026400000";
        let (status, plan) = get_json_from(app.clone(), &format!("{plan_url}&anchor=630.35")).await;
        assert_eq!(status, StatusCode::OK, "{plan}");
        assert_eq!(plan["underlying"], "qqq");
        assert_eq!(plan["expiries"][0]["date"], "2026-12-14");
        assert_eq!(plan["expiries"][0]["expiry"], "qqq-261214");
        let contracts = plan["expiries"][0]["contracts"].as_array().unwrap();
        assert_eq!(contracts.len(), 18);
        let call = contracts
            .iter()
            .find(|contract| contract["strike"] == "650" && contract["right"] == "call")
            .expect("650 call");
        assert_eq!(call["contract"], 185_200_908u64);
        assert_eq!(call["series"], "qqq-261214-650-c");
        assert_eq!(plan["conflicts"].as_array().unwrap().len(), 0);
        assert_eq!(plan["capacity"]["maxProcessesPerPod"], 100);
        assert_eq!(plan["capacity"]["plannedContracts"], 36);

        // Same inputs give the same plan; no live anchor is a reported
        // conflict rather than a fabricated ladder.
        let (status, replay) =
            get_json_from(app.clone(), &format!("{plan_url}&anchor=630.35")).await;
        assert_eq!(status, StatusCode::OK, "{replay}");
        assert_eq!(plan, replay);
        let (status, missing) = get_json_from(app.clone(), plan_url).await;
        assert_eq!(status, StatusCode::OK, "{missing}");
        assert_eq!(missing["conflicts"][0]["code"], "anchor_missing");
        assert!(
            missing["expiries"][0]["contracts"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        // Query overrides let a preview target another underlying without
        // touching the service spec.
        let (status, spy) = get_json_from(
            app.clone(),
            &format!("{plan_url}&anchor=630.35&underlying=spy"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{spy}");
        assert_eq!(spy["underlying"], "spy");
        assert!(
            spy["expiries"][0]["contracts"]
                .as_array()
                .unwrap()
                .iter()
                .all(|contract| contract["series"].as_str().unwrap().starts_with("spy-"))
        );
        let (status, error) =
            get_json_from(app.clone(), "/api/v1/option-ledger-services/missing/plan").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
        assert_eq!(error["error"], "option_ledger_service_not_found");

        // Preview only: the catalog is unchanged.
        let after = store.snapshot();
        assert_eq!(after.option_expiries.len(), before_expiries);
        assert_eq!(after.option_series.len(), before_series);

        // A placement shard that is not in the catalog is a fail-closed
        // conflict, not a silent no-capacity plan.
        let mut update = created["optionLedgerService"].clone();
        update["spec"]["listing"]["placement"]["shard"] = json!("missing-shard");
        let (status, updated) = put_json_to(
            app.clone(),
            "/api/v1/option-ledger-services/options-daily",
            update,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        let (status, missing_shard) =
            get_json_from(app, &format!("{plan_url}&anchor=630.35")).await;
        assert_eq!(status, StatusCode::OK, "{missing_shard}");
        assert!(
            missing_shard["conflicts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|conflict| conflict["code"] == "shard_missing")
        );
    }

    #[tokio::test]
    async fn option_ledger_plan_uses_template_snapshot_after_shard_deleted() {
        let store = Arc::new(Store::in_memory(true));
        store
            .mutate(|catalog| {
                let service: crate::model::OptionLedgerService = serde_json::from_value(json!({
                    "name": "options-daily",
                    "namespace": "match-eu-1",
                    "spec": {
                        "cell": "eu-1",
                        "image": "matchengine-options-ledger:v1",
                        "replicas": 1,
                        "storage": { "className": "local-path", "size": "1Gi" },
                        "apiPort": 7400,
                        "instancePrefix": "options",
                        "spotLedger": "ledger-ha",
                        "asset": "USD",
                        "listing": {
                            "enabled": true,
                            "dryRun": true,
                            "cadence": "daily",
                            "timezone": "America/New_York",
                            "underlying": "qqq",
                            "session": { "liveExpiries": 1 },
                            "strike": {
                                "anchor": "fixed",
                                "fixedAnchor": "650",
                                "spacing": "10",
                                "eachSide": 1,
                                "minStrikes": 1
                            },
                            "placement": {
                                "shard": "qqq-options",
                                "templateShard": "qqq-options-261225",
                                "shardPerExpiry": true,
                                "firstContractId": 100000000
                            }
                        }
                    },
                    "status": {
                        "templateShard": {
                            "name": "qqq-options-261225",
                            "spec": {
                                "cell": "eu-1",
                                "image": "matchengine-raft:v1",
                                "packing": {
                                    "mode": "supervisor",
                                    "maxProcessesPerPod": 64
                                }
                            }
                        }
                    }
                }))
                .unwrap();
                catalog
                    .option_ledger_services
                    .insert(service.name.clone(), service);
                Ok(())
            })
            .await
            .unwrap();
        let app = router(store.clone());
        assert!(
            !store.snapshot().shards.contains_key("qqq-options-261225"),
            "template shard CR is already deleted"
        );
        let (status, plan) = get_json_from(
            app,
            "/api/v1/option-ledger-services/options-daily/plan?nowMs=1797026400000&anchor=630.35",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{plan}");
        assert!(
            plan["conflicts"]
                .as_array()
                .unwrap()
                .iter()
                .all(|conflict| conflict["code"] != "shard_missing"),
            "{plan}"
        );
        assert!(!plan["expiries"].as_array().unwrap().is_empty(), "{plan}");
    }

    #[tokio::test]
    async fn option_ledger_listing_validation_requires_the_placement() {
        let store = Arc::new(Store::in_memory(true));
        let app = router(store);
        let body = json!({
            "name": "options-daily",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-options-ledger:v1",
                "replicas": 1,
                "storage": { "className": "local-path", "size": "1Gi" },
                "apiPort": 7400,
                "instancePrefix": "options",
                "spotLedger": "ledger-ha",
                "asset": "USD",
                "listing": {
                    "enabled": true,
                    "underlying": "qqq"
                }
            }
        });
        let (status, error) = post_json_to(app, "/api/v1/option-ledger-services", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(error["error"], "listing_first_contract_id_required");
    }

    #[tokio::test]
    async fn option_ledger_service_can_be_created_scaled_upgraded_and_rolled_back() {
        let store = Arc::new(Store::in_memory(true));
        store
            .mutate(|catalog| {
                use crate::model::{
                    LedgerService, OptionExpiry, OptionSeries, OptionUnderlying, OptionsRiskPolicy,
                };
                let spot: LedgerService = serde_json::from_value(json!({
                    "name": "ledger-ha",
                    "namespace": "match-eu-1",
                    "spec": {
                        "cell": "eu-1",
                        "image": "matchengine-ledger:arm64-v40",
                        "replicas": 3,
                        "storage": { "className": "local-path", "size": "1Gi" },
                        "apiPort": 7100,
                        "instancePrefix": "ledger",
                        "targets": [],
                        "workers": { "ingestor": false, "dispatcher": false }
                    }
                }))
                .unwrap();
                catalog.ledger_services.insert(spot.name.clone(), spot);
                let underlying: OptionUnderlying = serde_json::from_value(json!({
                    "name": "qqq",
                    "namespace": "match-eu-1",
                    "spec": { "code": "QQQ", "quote": "USD", "settlement": "USD" }
                }))
                .unwrap();
                catalog
                    .option_underlyings
                    .insert(underlying.name.clone(), underlying);
                let expiry: OptionExpiry = serde_json::from_value(json!({
                    "name": "qqq-261225",
                    "namespace": "match-eu-1",
                    "spec": {
                        "expiryTs": 1798156800000_u64,
                        "lastTradeTs": 1798070400000_u64,
                        "settlementTs": 1798243200000_u64,
                        "settlementPrice": "600",
                        "minSources": 1
                    }
                }))
                .unwrap();
                catalog.option_expiries.insert(expiry.name.clone(), expiry);
                let series: OptionSeries = serde_json::from_value(json!({
                    "name": "qqq-261225-500-c",
                    "namespace": "match-eu-1",
                    "spec": {
                        "underlying": "qqq",
                        "expiry": "qqq-261225",
                        "symbol": "btcusdt",
                        "strike": "500",
                        "right": "call",
                        "priceTick": "0.01",
                        "qtyStep": "1"
                    }
                }))
                .unwrap();
                catalog.option_series.insert(series.name.clone(), series);
                let policy: OptionsRiskPolicy = serde_json::from_value(json!({
                    "name": "qqq-policy",
                    "namespace": "match-eu-1",
                    "spec": { "underlying": "QQQ" }
                }))
                .unwrap();
                catalog
                    .options_risk_policies
                    .insert(policy.name.clone(), policy);
                Ok(())
            })
            .await
            .unwrap();
        let app = router(store.clone());
        let body = json!({
            "name": "options-qqq",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-options-ledger:v1",
                "replicas": 1,
                "storage": { "className": "local-path", "size": "1Gi" },
                "apiPort": 7400,
                "instancePrefix": "options",
                "spotLedger": "ledger-ha",
                "escrowUser": 18446744073709551615u64,
                "asset": "USD",
                "walSync": false,
                "riskPolicy": "qqq-policy",
                "contracts": [{
                    "contract": 1,
                    "target": 31,
                    "series": "qqq-261225-500-c",
                    "engineId": 1
                }],
                "workers": {
                    "dispatcher": true,
                    "ingestor": true,
                    "bridge": true,
                    "expiry": true,
                    "risk": true,
                    "pollMs": 100,
                    "pageLimit": 128,
                    "riskIntervalMs": 1000,
                    "riskMaxDecisions": 8
                }
            }
        });
        let (status, created) =
            post_json_to(app.clone(), "/api/v1/option-ledger-services", body).await;
        assert_eq!(status, StatusCode::OK, "{created}");
        assert_eq!(created["optionLedgerService"]["spec"]["replicas"], 1);

        let (status, list) = get_json_from(app.clone(), "/api/v1/option-ledger-services").await;
        assert_eq!(status, StatusCode::OK, "{list}");
        assert_eq!(list["items"].as_array().unwrap().len(), 1);

        let (status, detail) =
            get_json_from(app.clone(), "/api/v1/option-ledger-services/options-qqq").await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        assert_eq!(
            detail["urls"]["api"],
            "options-qqq.match-eu-1.svc.cluster.local:7400"
        );
        assert_eq!(
            detail["urls"]["spotLedger"],
            "ledger-ha.match-eu-1.svc.cluster.local:7100"
        );
        assert_eq!(
            detail["urls"]["console"],
            "/api/v1/option-ledger-services/options-qqq/console/"
        );
        assert_eq!(detail["contracts"][0]["series"], "qqq-261225-500-c");

        let (status, manifests) = get_json_from(
            app.clone(),
            "/api/v1/option-ledger-services/options-qqq/manifests",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{manifests}");
        let items = manifests["items"].as_array().unwrap();
        let deployments = items
            .iter()
            .filter(|item| item["kind"] == "Deployment")
            .count();
        // New cells default to supervisor mode: one worker pod hosts the
        // batched expiry/risk children and the three singletons.
        assert_eq!(deployments, 1, "{items:?}");
        let config = items
            .iter()
            .find(|item| item["kind"] == "ConfigMap")
            .unwrap();
        assert!(
            config["data"]["contracts.json"]
                .as_str()
                .unwrap()
                .contains("QQQ")
        );
        assert!(
            config["data"]["risk-policy.json"]
                .as_str()
                .unwrap()
                .contains("QQQ")
        );

        let (status, scaled) = post_json_to(
            app.clone(),
            "/api/v1/option-ledger-services/options-qqq/scale",
            json!({ "replicas": 3 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{scaled}");
        assert_eq!(scaled["replicas"], 3);

        let (status, upgraded) = post_json_to(
            app.clone(),
            "/api/v1/option-ledger-services/options-qqq/upgrade",
            json!({ "image": "matchengine-options-ledger:v2", "release": { "wireVersion": 2, "snapshotVersion": 2 } }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{upgraded}");
        assert_eq!(upgraded["previousImage"], "matchengine-options-ledger:v1");
        let (status, detail) =
            get_json_from(app.clone(), "/api/v1/option-ledger-services/options-qqq").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            detail["optionLedgerService"]["status"]["previousImage"],
            "matchengine-options-ledger:v1"
        );

        let (status, rolled) = post_json_to(
            app.clone(),
            "/api/v1/option-ledger-services/options-qqq/rollback",
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{rolled}");
        assert_eq!(rolled["image"], "matchengine-options-ledger:v1");
        assert_eq!(
            store.snapshot().option_ledger_services["options-qqq"]
                .spec
                .image,
            "matchengine-options-ledger:v1"
        );
        let (status, noop) = post_json_to(
            app.clone(),
            "/api/v1/option-ledger-services/options-qqq/upgrade",
            json!({ "image": "matchengine-options-ledger:v1" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{noop}");
        assert_eq!(noop["changed"], false);

        let mut update = created["optionLedgerService"].clone();
        update["spec"]["image"] = json!("matchengine-options-ledger:v1b");
        update["spec"]["paused"] = json!(true);
        let (status, updated) = put_json_to(
            app.clone(),
            "/api/v1/option-ledger-services/options-qqq",
            update,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/api/v1/option-ledger-services/options-qqq?confirm=options-qqq&acknowledgeBackup=true")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let (_, audit) = get_json_from(app, "/api/v1/audit?limit=100").await;
        let actions: Vec<&str> = audit["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["action"].as_str())
            .collect();
        for expected in [
            "create-option-ledger-service",
            "update-option-ledger-service",
            "scale-option-ledger-service",
            "upgrade-option-ledger-service",
            "rollback-option-ledger-service",
            "delete-option-ledger-service",
        ] {
            assert!(actions.contains(&expected), "missing {expected}: {audit}");
        }
        assert_eq!(
            actions
                .iter()
                .filter(|action| **action == "upgrade-option-ledger-service")
                .count(),
            2,
            "{audit}"
        );
    }

    #[tokio::test]
    async fn perp_ledger_service_can_be_created_rendered_and_upgraded() {
        let app = app();
        let spot = json!({
            "name": "ledger-ha",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-ledger:arm64-v40",
                "replicas": 3,
                "storage": { "className": "local-path", "size": "1Gi" },
                "apiPort": 7100,
                "instancePrefix": "ledger",
                "targets": [],
                "workers": { "ingestor": false, "dispatcher": false }
            }
        });
        let (status, body) = post_json_to(app.clone(), "/api/v1/ledger-services", spot).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let body = json!({
            "name": "perp-btcusdt",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-perp-ledger:mvp-v1",
                "replicas": 1,
                "storage": { "className": "local-path", "size": "1Gi" },
                "apiPort": 7200,
                "instancePrefix": "perp",
                "spotLedger": "ledger-ha",
                "escrowUser": 18446744073709551615u64,
                "asset": "USDT",
                "walSync": false,
                "markets": [{
                    "symbol": "btcusdt",
                    "target": 1,
                    "instrument": 1,
                    "maxLeverage": 20,
                    "takerFee": "0.0004"
                }],
                "workers": {
                    "dispatcher": true,
                    "ingestor": true,
                    "bridge": true,
                    "pollMs": 100,
                    "pageLimit": 128,
                    "startAtOldest": true
                }
            }
        });
        let (status, created) =
            post_json_to(app.clone(), "/api/v1/perp-ledger-services", body).await;
        assert_eq!(status, StatusCode::OK, "{created}");
        assert_eq!(created["perpLedgerService"]["spec"]["replicas"], 1);

        let (status, list) = get_json_from(app.clone(), "/api/v1/perp-ledger-services").await;
        assert_eq!(status, StatusCode::OK, "{list}");
        assert_eq!(list["items"].as_array().unwrap().len(), 1);

        let (status, detail) =
            get_json_from(app.clone(), "/api/v1/perp-ledger-services/perp-btcusdt").await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        assert_eq!(
            detail["urls"]["api"],
            "perp-btcusdt.match-eu-1.svc.cluster.local:7200"
        );
        assert_eq!(
            detail["urls"]["spotLedger"],
            "ledger-ha.match-eu-1.svc.cluster.local:7100"
        );
        assert_eq!(
            detail["urls"]["console"],
            "/api/v1/perp-ledger-services/perp-btcusdt/console/"
        );

        let (status, manifests) = get_json_from(
            app.clone(),
            "/api/v1/perp-ledger-services/perp-btcusdt/manifests",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{manifests}");
        let items = manifests["items"].as_array().unwrap();
        let kinds: Vec<&str> = items
            .iter()
            .map(|item| item["kind"].as_str().unwrap())
            .collect();
        assert!(kinds.contains(&"StatefulSet"), "{kinds:?}");
        assert_eq!(
            kinds.iter().filter(|kind| **kind == "Deployment").count(),
            6,
            "{kinds:?}"
        );
        let stateful_set = items
            .iter()
            .find(|item| item["kind"] == "StatefulSet")
            .expect("StatefulSet");
        let script = stateful_set["spec"]["template"]["spec"]["containers"][0]["args"][0]
            .as_str()
            .unwrap();
        assert!(script.contains("--bootstrap-instruments /etc/perp/instruments.json"));
        assert!(script.contains("--wal-sync false"));
        let bridge = items
            .iter()
            .find(|item| {
                item["kind"] == "Deployment" && item["metadata"]["name"] == "perp-btcusdt-bridge"
            })
            .expect("bridge Deployment");
        assert_eq!(
            bridge["spec"]["template"]["metadata"]["labels"]["matching.io/perp-bridge"],
            "true"
        );
        let config = items
            .iter()
            .find(|item| {
                item["kind"] == "ConfigMap" && item["data"].get("instruments.json").is_some()
            })
            .expect("bootstrap ConfigMap");
        let instruments: Value =
            serde_json::from_str(config["data"]["instruments.json"].as_str().unwrap()).unwrap();
        assert_eq!(instruments[0]["symbolId"], 3);
        assert_eq!(instruments[0]["target"], 1);
        assert_eq!(instruments[0]["base"], "BTC");
        assert_eq!(instruments[0]["quote"], "USDT");

        let (status, error) = post_json_to(
            app.clone(),
            "/api/v1/perp-ledger-services/perp-btcusdt/rollback",
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert_eq!(error["error"], "no_previous_image");

        let (status, body) = post_json_to(
            app.clone(),
            "/api/v1/perp-ledger-services/perp-btcusdt/upgrade",
            json!({ "image": "matchengine-perp-ledger:mvp-v2" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["previousImage"], "matchengine-perp-ledger:mvp-v1");
        let (status, noop) = post_json_to(
            app.clone(),
            "/api/v1/perp-ledger-services/perp-btcusdt/upgrade",
            json!({ "image": "matchengine-perp-ledger:mvp-v2" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{noop}");
        assert_eq!(noop["changed"], false);
        let (_, detail) =
            get_json_from(app.clone(), "/api/v1/perp-ledger-services/perp-btcusdt").await;
        assert_eq!(
            detail["perpLedgerService"]["status"]["previousImage"],
            "matchengine-perp-ledger:mvp-v1"
        );
        let (status, rolled) = post_json_to(
            app.clone(),
            "/api/v1/perp-ledger-services/perp-btcusdt/rollback",
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{rolled}");
        assert_eq!(rolled["image"], "matchengine-perp-ledger:mvp-v1");
        assert_eq!(rolled["previousImage"], "matchengine-perp-ledger:mvp-v2");
        let (_, detail) =
            get_json_from(app.clone(), "/api/v1/perp-ledger-services/perp-btcusdt").await;
        assert_eq!(
            detail["perpLedgerService"]["spec"]["image"],
            "matchengine-perp-ledger:mvp-v1"
        );
        let (_, audit) = get_json_from(app, "/api/v1/audit?limit=50").await;
        let actions: Vec<&str> = audit["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["action"].as_str())
            .collect();
        assert!(actions.contains(&"create-perp-ledger-service"), "{audit}");
        assert!(actions.contains(&"rollback-perp-ledger-service"), "{audit}");
        assert_eq!(
            actions
                .iter()
                .filter(|action| **action == "upgrade-perp-ledger-service")
                .count(),
            2,
            "{audit}"
        );
    }

    fn mutation_request(origin: &str, host: &str) -> Request<Body> {
        Request::builder()
            .method(Method::POST)
            .uri("/api/v1/shards")
            .header(header::HOST, host)
            .header(header::ORIGIN, origin)
            .body(Body::empty())
            .unwrap()
    }

    #[test]
    fn mutations_require_a_matching_origin_or_no_origin() {
        assert!(origin_allowed(&mutation_request(
            "http://console.example",
            "console.example"
        )));
        assert!(!origin_allowed(&mutation_request(
            "http://evil.example",
            "console.example"
        )));
        assert!(!origin_allowed(&mutation_request(
            "null",
            "console.example"
        )));
        let cli = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/shards")
            .header(header::HOST, "console.example")
            .body(Body::empty())
            .unwrap();
        assert!(origin_allowed(&cli));
    }

    #[tokio::test]
    async fn audit_log_is_durable_filterable_paginated_and_exportable() {
        let dir = std::env::temp_dir().join(format!(
            "k8s-control-plane-api-audit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let catalog_path = dir.join("catalog.json");
        let audit_path = dir.join("audit.jsonl");
        let store = Arc::new(
            Store::open_with_audit(Some(catalog_path.clone()), true, Some(audit_path.clone()))
                .unwrap(),
        );
        let app = router(store.clone());
        let mut bundle = crate::bundle::demo_bundles().remove(0);
        bundle.symbols[0].spec.owner = "audit-alice".to_string();
        let shard_name = bundle.shard.name.clone();
        let symbol_name = bundle.symbols[0].name.clone();
        let headers = [
            ("content-type", "application/json"),
            ("x-request-id", "trace-audit-full-1"),
            ("x-actor", "alice"),
            ("x-audit-reason", "ticket OPS-77 rotation"),
            ("x-operation-id", "op-77"),
            ("x-approval-id", "CHG-77"),
        ];
        let (status, text) = request_text(
            app.clone(),
            "POST",
            "/api/v1/bundles",
            &headers,
            &serde_json::to_string(&bundle).unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let (status, text) = request_text(
            app.clone(),
            "POST",
            "/api/v1/shards/fx-eu-01/simulate?scenario=ready",
            &[
                ("content-type", "application/json"),
                ("x-request-id", "trace-audit-full-2"),
                ("x-actor", "bob"),
            ],
            "{}",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");

        let (status, filtered) =
            get_json_from(app.clone(), "/api/v1/audit?requestId=trace-audit-full-1").await;
        assert_eq!(status, StatusCode::OK, "{filtered}");
        assert_eq!(filtered["persistent"], true);
        assert_eq!(filtered["total"], 1);
        let entry = &filtered["items"][0];
        assert_eq!(entry["action"], "upsert-bundle");
        assert_eq!(entry["target"], shard_name);
        assert_eq!(entry["actor"], "alice");
        assert_eq!(entry["source"], "manager");
        assert_eq!(entry["requestId"], "trace-audit-full-1");
        assert_eq!(entry["reason"], "ticket OPS-77 rotation");
        assert_eq!(entry["operationId"], "op-77");
        assert_eq!(entry["approvalId"], "CHG-77");
        assert!(entry["atMs"].as_u64().unwrap() > 0);
        let changes = entry["diff"]["changed"].as_array().unwrap();
        let symbol_entity = format!("symbols/{symbol_name}");
        assert!(
            changes.iter().any(|change| {
                change["entity"] == symbol_entity
                    && change["changes"].as_array().is_some_and(|fields| {
                        fields.iter().any(|field| {
                            field["path"] == "spec.owner"
                                && field["before"] == "fx-team"
                                && field["after"] == "audit-alice"
                        })
                    })
            }),
            "missing symbol owner diff: {entry}"
        );
        assert_eq!(entry["before"][&symbol_entity]["spec"]["owner"], "fx-team");
        assert_eq!(
            entry["after"][&symbol_entity]["spec"]["owner"],
            "audit-alice"
        );

        for (query, expected_total) in [
            ("actor=alice", 1),
            ("action=simulate", 1),
            ("target=fx-eu-01&action=upsert-bundle", 1),
            ("operationId=op-77", 1),
            ("approvalId=CHG-77", 1),
            ("q=audit-alice", 1),
            ("requestId=trace-audit-full-2", 1),
        ] {
            let (status, body) =
                get_json_from(app.clone(), &format!("/api/v1/audit?{query}")).await;
            assert_eq!(status, StatusCode::OK, "{query}: {body}");
            assert_eq!(body["total"], expected_total, "{query}: {body}");
        }
        let at = entry["at"].as_u64().unwrap();
        let (_, same_second) = get_json_from(
            app.clone(),
            &format!("/api/v1/audit?actor=alice&from={at}&to={at}"),
        )
        .await;
        assert_eq!(same_second["total"], 1);
        let (_, before_window) = get_json_from(
            app.clone(),
            &format!("/api/v1/audit?actor=alice&to={}", at.saturating_sub(1)),
        )
        .await;
        assert_eq!(before_window["total"], 0);
        let (_, after_window) = get_json_from(
            app.clone(),
            &format!("/api/v1/audit?actor=alice&from={}", at + 1),
        )
        .await;
        assert_eq!(after_window["total"], 0);

        let (_, page) = get_json_from(app.clone(), "/api/v1/audit?limit=1&offset=0").await;
        assert_eq!(page["limit"], 1);
        assert_eq!(page["offset"], 0);
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        assert!(page["total"].as_u64().unwrap() >= 3);
        assert_eq!(page["hasMore"], true);
        assert_eq!(page["nextOffset"], 1);
        let (_, next) = get_json_from(app.clone(), "/api/v1/audit?limit=1&offset=1").await;
        assert_eq!(next["offset"], 1);
        assert_eq!(next["items"].as_array().unwrap().len(), 1);
        assert_ne!(next["items"][0]["id"], page["items"][0]["id"]);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/audit/export?format=csv&actor=alice")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("text/csv")
        );
        assert!(
            response
                .headers()
                .get(header::CONTENT_DISPOSITION)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("control-plane-audit.csv")
        );
        let csv = String::from_utf8(
            response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .to_vec(),
        )
        .unwrap();
        assert!(
            csv.starts_with("id,at,atMs,actor,source,action,target"),
            "{csv}"
        );
        assert_eq!(csv.lines().count(), 2, "{csv}");
        assert!(csv.contains("alice") && csv.contains("upsert-bundle"));
        assert!(!csv.contains("bob"));

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/audit/export?format=jsonl&actor=alice")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("application/x-ndjson")
        );
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let lines: Vec<&str> = std::str::from_utf8(&bytes).unwrap().lines().collect();
        assert_eq!(lines.len(), 1);
        let exported: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(exported["actor"], "alice");
        assert_eq!(exported["approvalId"], "CHG-77");

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/audit/export?format=json&actor=alice")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let exported: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(exported.as_array().unwrap().len(), 1);
        assert_eq!(exported[0]["operationId"], "op-77");

        let (status, bad) = get_json_from(app.clone(), "/api/v1/audit/export?format=xml").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(bad["error"], "audit_format");

        drop(app);
        let lines: Vec<Value> = std::fs::read_to_string(&audit_path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 2, "{lines:?}");
        let reopened = Arc::new(
            Store::open_with_audit(Some(catalog_path.clone()), false, Some(audit_path.clone()))
                .unwrap(),
        );
        assert!(
            reopened
                .snapshot()
                .audit
                .iter()
                .any(|entry| entry.request_id == "trace-audit-full-1" && entry.actor == "alice")
        );
        let app = router(reopened);
        let (status, text) = request_text(
            app.clone(),
            "POST",
            "/api/v1/shards/fx-eu-01/simulate?scenario=ready",
            &[
                ("content-type", "application/json"),
                ("x-request-id", "trace-audit-full-3"),
                ("x-actor", "carol"),
            ],
            "{}",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let (_, carol) = get_json_from(app, "/api/v1/audit?actor=carol").await;
        assert_eq!(carol["total"], 1, "{carol}");
        assert!(carol["items"][0]["id"].as_u64().unwrap() > entry["id"].as_u64().unwrap());
        assert_eq!(
            std::fs::read_to_string(&audit_path)
                .unwrap()
                .lines()
                .count(),
            3
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn audit_records_console_actions_but_not_console_reads() {
        let upstream = spawn_mock_console(SPOT_CONSOLE_HTML, SPOT_CONSOLE_JS).await;
        let store = store_with_console_services().await;
        let port = upstream.port();
        store
            .mutate(|catalog| {
                let deployment = catalog
                    .deployments
                    .values_mut()
                    .find(|deployment| {
                        deployment.spec.shard_ref == "fx-eu-01"
                            && deployment.spec.symbol_ref == "eurusd"
                    })
                    .expect("eurusd deployment");
                deployment.spec.placement.http_port = port;
                Ok(())
            })
            .await
            .unwrap();
        let app = router_with_options(
            store.clone(),
            ConsoleOptions {
                host: Some("127.0.0.1".to_string()),
                ledger_host: Some("127.0.0.1".to_string()),
                ledger_port: Some(port),
            },
        );

        let audit_len = store.snapshot().audit.len();
        let (status, body) = request_text(
            app.clone(),
            "GET",
            "/api/v1/ledger-services/ledger-ha/console/api/node",
            &[],
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            store.snapshot().audit.len(),
            audit_len,
            "console reads must not create audit rows"
        );

        let ledger_headers = [
            ("content-type", "application/json"),
            ("x-console-action", "1"),
            ("x-actor", "alice"),
            ("x-audit-reason", "snapshot for upgrade"),
            ("x-operation-id", "op-console-1"),
            ("x-approval-id", "CHG-console-1"),
            ("x-request-id", "trace-console-ledger-1"),
        ];
        let (status, body) = request_text(
            app.clone(),
            "POST",
            "/api/v1/ledger-services/ledger-ha/console/api/actions/snapshot",
            &ledger_headers,
            "{}",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let entry = store.snapshot().audit.last().cloned().expect("audit row");
        assert_eq!(entry.action, "console-spot-ledger-api-actions-snapshot");
        assert_eq!(entry.target, "spot-ledger/ledger-ha");
        assert_eq!(entry.actor, "alice");
        assert_eq!(entry.source, "console");
        assert_eq!(entry.reason, "snapshot for upgrade");
        assert_eq!(entry.operation_id, "op-console-1");
        assert_eq!(entry.approval_id, "CHG-console-1");
        assert_eq!(entry.request_id, "trace-console-ledger-1");
        assert_eq!(entry.before["method"], "POST");
        assert_eq!(entry.before["path"], "/console/api/actions/snapshot");
        assert_eq!(entry.before["request"], json!({}));
        assert_eq!(entry.after["status"], 200);
        assert_eq!(entry.after["response"]["mock"], true);
        assert_eq!(entry.diff["remote"], true);
        assert_eq!(entry.diff["response"]["body"], "{}");

        let audit_len = store.snapshot().audit.len();
        let (status, body) = request_text(
            app.clone(),
            "GET",
            "/api/v1/shards/fx-eu-01/processes/eurusd/pods/0/console/api/node",
            &[],
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(store.snapshot().audit.len(), audit_len);

        let engine_headers = [
            ("content-type", "application/json"),
            ("x-console-action", "1"),
            ("x-actor", "bob"),
            ("x-request-id", "trace-console-engine-1"),
        ];
        let (status, body) = request_text(
            app,
            "POST",
            "/api/v1/shards/fx-eu-01/processes/eurusd/pods/0/console/api/actions/snapshot",
            &engine_headers,
            "{\"force\":true}",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let entry = store.snapshot().audit.last().cloned().expect("audit row");
        assert_eq!(entry.action, "console-engine-api-actions-snapshot");
        assert_eq!(entry.target, "fx-eu-01/eurusd/pod-0");
        assert_eq!(entry.actor, "bob");
        assert_eq!(entry.source, "console");
        assert_eq!(entry.request_id, "trace-console-engine-1");
        assert_eq!(entry.before["request"], json!({"force": true}));
        assert_eq!(entry.after["status"], 200);
        assert_eq!(entry.diff["remote"], true);
    }

    #[test]
    fn simulation_is_refused_in_crd_mode() {
        let error = simulation_allowed_in_store("crd").unwrap_err();
        assert_eq!(error.code, "simulate_live_mode");
        assert_eq!(error.status, StatusCode::CONFLICT);
        assert!(simulation_allowed_in_store("json").is_ok());
        assert!(simulation_allowed_in_store("memory").is_ok());
    }

    #[test]
    fn option_ledger_address_matching_understands_cluster_dns_and_schemes() {
        for address in [
            "options-qqq:7400",
            "options-qqq.match-eu-1:7400",
            "options-qqq.match-eu-1.svc:7400",
            "options-qqq.match-eu-1.svc.cluster.local:7400",
            "http://options-qqq.match-eu-1.svc.cluster.local:7400/",
            "https://OPTIONS-QQQ.match-eu-1.svc.cluster.local:7400",
        ] {
            assert!(
                option_ledger_matches_address(address, "options-qqq", "match-eu-1", 7400),
                "{address}"
            );
        }
        for address in [
            "",
            "options-other.match-eu-1.svc.cluster.local:7400",
            "options-qqq.match-eu-1.svc.cluster.local:7401",
            "http://127.0.0.1:7400",
        ] {
            assert!(
                !option_ledger_matches_address(address, "options-qqq", "match-eu-1", 7400),
                "{address}"
            );
        }
    }

    #[tokio::test]
    async fn option_ledger_delete_requires_confirm_pause_dependencies_and_backup_ack() {
        let store = Arc::new(Store::in_memory(true));
        store
            .mutate(|catalog| {
                use crate::model::{
                    LedgerService, OptionExpiry, OptionSeries, OptionUnderlying, OptionsRiskPolicy,
                };
                let spot: LedgerService = serde_json::from_value(json!({
                    "name": "ledger-ha",
                    "namespace": "match-eu-1",
                    "spec": {
                        "cell": "eu-1",
                        "image": "matchengine-ledger:arm64-v40",
                        "replicas": 3,
                        "storage": { "className": "local-path", "size": "1Gi" },
                        "apiPort": 7100,
                        "instancePrefix": "ledger",
                        "targets": [],
                        "workers": { "ingestor": false, "dispatcher": false }
                    }
                }))
                .unwrap();
                catalog.ledger_services.insert(spot.name.clone(), spot);
                let underlying: OptionUnderlying = serde_json::from_value(json!({
                    "name": "qqq",
                    "namespace": "match-eu-1",
                    "spec": { "code": "QQQ", "quote": "USD", "settlement": "USD" }
                }))
                .unwrap();
                catalog
                    .option_underlyings
                    .insert(underlying.name.clone(), underlying);
                let expiry: OptionExpiry = serde_json::from_value(json!({
                    "name": "qqq-261225",
                    "namespace": "match-eu-1",
                    "spec": {
                        "expiryTs": 1798156800000_u64,
                        "lastTradeTs": 1798070400000_u64,
                        "settlementTs": 1798243200000_u64,
                        "settlementPrice": "600",
                        "minSources": 1
                    }
                }))
                .unwrap();
                catalog.option_expiries.insert(expiry.name.clone(), expiry);
                let series: OptionSeries = serde_json::from_value(json!({
                    "name": "qqq-261225-500-c",
                    "namespace": "match-eu-1",
                    "spec": {
                        "underlying": "qqq",
                        "expiry": "qqq-261225",
                        "symbol": "btcusdt",
                        "strike": "500",
                        "right": "call",
                        "priceTick": "0.01",
                        "qtyStep": "1"
                    }
                }))
                .unwrap();
                catalog.option_series.insert(series.name.clone(), series);
                let policy: OptionsRiskPolicy = serde_json::from_value(json!({
                    "name": "qqq-policy",
                    "namespace": "match-eu-1",
                    "spec": { "underlying": "QQQ" }
                }))
                .unwrap();
                catalog
                    .options_risk_policies
                    .insert(policy.name.clone(), policy);
                Ok(())
            })
            .await
            .unwrap();
        let app = router(store.clone());
        let body = json!({
            "name": "options-qqq",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-options-ledger:v1",
                "replicas": 1,
                "storage": { "className": "local-path", "size": "1Gi" },
                "apiPort": 7400,
                "instancePrefix": "options",
                "spotLedger": "ledger-ha",
                "escrowUser": 18446744073709551615u64,
                "asset": "USD",
                "walSync": false,
                "riskPolicy": "qqq-policy",
                "contracts": [{
                    "contract": 1,
                    "target": 31,
                    "series": "qqq-261225-500-c",
                    "engineId": 1
                }],
                "workers": {
                    "dispatcher": true,
                    "ingestor": true,
                    "bridge": true,
                    "expiry": true,
                    "risk": true,
                    "pollMs": 100,
                    "pageLimit": 128,
                    "riskIntervalMs": 1000,
                    "riskMaxDecisions": 8
                }
            }
        });
        let (status, created) =
            post_json_to(app.clone(), "/api/v1/option-ledger-services", body).await;
        assert_eq!(status, StatusCode::OK, "{created}");

        async fn delete(app: Router, uri: &str, headers: &[(&str, &str)]) -> (StatusCode, Value) {
            let mut builder = Request::builder().method("DELETE").uri(uri);
            for (name, value) in headers {
                builder = builder.header(*name, *value);
            }
            let response = app
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = response.status();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            (
                status,
                serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            )
        }

        let base = "/api/v1/option-ledger-services/options-qqq";
        let (status, error) = delete(app.clone(), base, &[]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(error["error"], "confirmation_required");
        let (status, error) = delete(
            app.clone(),
            &format!("{base}?confirm=wrong&acknowledgeBackup=true"),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(error["error"], "confirmation_required");
        let (status, error) = delete(
            app.clone(),
            &format!("{base}?confirm=options-qqq&acknowledgeBackup=true"),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert_eq!(error["error"], "option_ledger_not_paused");

        let (status, paused) = post_json_to(app.clone(), &format!("{base}/pause"), json!({})).await;
        assert_eq!(status, StatusCode::OK, "{paused}");
        assert_eq!(paused["paused"], true);
        assert_eq!(paused["changed"], true);
        assert!(
            store.snapshot().option_ledger_services["options-qqq"]
                .spec
                .paused
        );
        let (status, again) = post_json_to(app.clone(), &format!("{base}/pause"), json!({})).await;
        assert_eq!(status, StatusCode::OK, "{again}");
        assert_eq!(again["changed"], false);
        let (status, resumed) =
            post_json_to(app.clone(), &format!("{base}/resume"), json!({})).await;
        assert_eq!(status, StatusCode::OK, "{resumed}");
        assert_eq!(resumed["paused"], false);
        assert_eq!(resumed["changed"], true);
        let (status, paused) = post_json_to(app.clone(), &format!("{base}/pause"), json!({})).await;
        assert_eq!(status, StatusCode::OK, "{paused}");
        assert!(
            store.snapshot().option_ledger_services["options-qqq"]
                .spec
                .paused
        );

        store
            .mutate(|catalog| {
                let system: crate::model::OrderSystem = serde_json::from_value(json!({
                    "name": "orders-options",
                    "namespace": "match-eu-1",
                    "spec": {
                        "cell": "eu-1",
                        "image": "matchengine-order-system:test",
                        "replicas": 1,
                        "port": 24300,
                        "ingress": "orders.match-eu-1.example",
                        "shards": [{"name": "users-0", "userIdMin": 0, "userIdMax": 999}],
                        "targets": [{
                            "symbol": "btcusdt",
                            "label": "BTC option",
                            "product": "options",
                            "optionsLedgerAddr": "http://options-qqq.match-eu-1.svc.cluster.local:7400",
                            "optionsContract": 1,
                            "optionsTarget": 31
                        }]
                    }
                }))
                .unwrap();
                catalog.order_systems.insert(system.name.clone(), system);
                Ok(())
            })
            .await
            .unwrap();
        let (status, error) = delete(
            app.clone(),
            &format!("{base}?confirm=options-qqq&acknowledgeBackup=true"),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert_eq!(error["error"], "option_ledger_referenced");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("orders-options")
        );
        store
            .mutate(|catalog| {
                catalog.order_systems.remove("orders-options");
                Ok(())
            })
            .await
            .unwrap();

        let (status, error) =
            delete(app.clone(), &format!("{base}?confirm=options-qqq"), &[]).await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert_eq!(error["error"], "backup_required");
        let (status, deleted) = delete(
            app.clone(),
            &format!("{base}?confirm=options-qqq&acknowledgeBackup=true"),
            &[("x-approval-id", "CHG-delete-1")],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{deleted}");
        assert_eq!(deleted["deleted"], "options-qqq");
        assert_eq!(deleted["backupAcknowledged"], true);
        assert!(
            !store
                .snapshot()
                .option_ledger_services
                .contains_key("options-qqq")
        );

        let (_, audit) = get_json_from(app, "/api/v1/audit?limit=100").await;
        let actions: Vec<&str> = audit["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["action"].as_str())
            .collect();
        for expected in [
            "create-option-ledger-service",
            "pause-option-ledger-service",
            "resume-option-ledger-service",
            "delete-option-ledger-service",
        ] {
            assert!(actions.contains(&expected), "missing {expected}: {audit}");
        }
        let deleted_entry = audit["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["action"] == "delete-option-ledger-service")
            .unwrap();
        assert_eq!(deleted_entry["approvalId"], "CHG-delete-1");
        assert!(
            deleted_entry["detail"]
                .as_str()
                .unwrap()
                .contains("acknowledged")
        );
    }

    #[tokio::test]
    async fn delivery_ledger_service_listing_allows_empty_contracts_and_validates_placement() {
        let store = store_with_console_services().await;
        let shard: crate::model::SymbolShard = serde_json::from_value(json!({
            "name": "quick-delivery-test",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "environment": "lab",
                "class": "Packed",
                "image": "matchengine-raft:test",
                "packing": { "mode": "supervisor", "maxProcessesPerPod": 4 },
                "network": { "httpBasePort": 21301 }
            }
        }))
        .unwrap();
        store
            .mutate(|catalog| {
                catalog.shards.insert(shard.name.clone(), shard);
                Ok(())
            })
            .await
            .unwrap();
        let app = router(store);
        let body = json!({
            "name": "delivery-listed",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-delivery-ledger:v1",
                "replicas": 1,
                "storage": { "className": "local-path", "size": "1Gi" },
                "apiPort": 7520,
                "instancePrefix": "delivery",
                "spotLedger": "ledger-ha",
                "asset": "BTC",
                "contracts": [],
                "listing": {
                    "enabled": true,
                    "dryRun": false,
                    "placement": {
                        "shard": "quick-delivery-test",
                        "firstContractId": 1,
                        "firstSymbolId": 101,
                        "epochYear": 2026
                    },
                    "contract": {
                        "mark": { "live": false, "mockIndex": "60000" }
                    }
                }
            }
        });
        let (status, created) = post_json_to(
            app.clone(),
            "/api/v1/delivery-ledger-services",
            body.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        assert!(
            created["deliveryLedgerService"]["spec"]["contracts"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let (status, detail) = get_json_from(
            app.clone(),
            "/api/v1/delivery-ledger-services/delivery-listed",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        assert!(
            detail["validation"]["errors"]
                .as_array()
                .unwrap()
                .is_empty(),
            "{detail}"
        );

        let mut bad = body.clone();
        bad["name"] = json!("delivery-bad-calendar");
        bad["spec"]["listing"]["expiryWeekday"] = json!("monday");
        let (status, error) =
            post_json_to(app.clone(), "/api/v1/delivery-ledger-services", bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(error["error"], "delivery_ledger_service_listing");

        let mut missing = body;
        missing["name"] = json!("delivery-missing-shard");
        missing["spec"]["apiPort"] = json!(7540);
        missing["spec"]["listing"]["placement"]["shard"] = json!("missing-shard");
        let (status, error) = post_json_to(app, "/api/v1/delivery-ledger-services", missing).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
        let issues = error["issues"].as_array().unwrap();
        assert!(
            issues.iter().any(|issue| {
                issue["code"] == "delivery_ledger_service_listing"
                    && issue["field"] == "spec.listing"
            }),
            "{error}"
        );
    }

    #[tokio::test]
    async fn delivery_ledger_service_can_be_created_paused_upgraded_and_rendered() {
        let store = store_with_console_services().await;
        let app = router(store.clone());
        let body = json!({
            "name": "delivery-btc",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-delivery-ledger:v1",
                "replicas": 1,
                "storage": { "className": "local-path", "size": "1Gi" },
                "apiPort": 7500,
                "instancePrefix": "delivery",
                "spotLedger": "ledger-ha",
                "asset": "BTC",
                "contracts": [{
                    "symbol": "btcusdt",
                    "target": 1,
                    "contract": 1,
                    "expiryTs": 1798185600000u64,
                    "mark": { "mockIndex": "60000" }
                }]
            }
        });
        let (status, created) =
            post_json_to(app.clone(), "/api/v1/delivery-ledger-services", body).await;
        assert_eq!(status, StatusCode::OK, "{created}");
        assert_eq!(created["deliveryLedgerService"]["name"], "delivery-btc");

        let (status, list) = get_json_from(app.clone(), "/api/v1/delivery-ledger-services").await;
        assert_eq!(status, StatusCode::OK, "{list}");
        assert_eq!(list["total"], 1);
        assert_eq!(list["items"][0]["name"], "delivery-btc");

        let (status, search) =
            get_json_from(app.clone(), "/api/v1/search?q=delivery-btc&limit=5").await;
        assert_eq!(status, StatusCode::OK, "{search}");
        assert!(
            search["hits"]
                .as_array()
                .unwrap()
                .iter()
                .any(|hit| hit["kind"] == "delivery"
                    && hit["name"] == "delivery-btc"
                    && hit["view"] == "delivery"),
            "missing delivery search hit: {search}"
        );

        let (status, catalog) = get_json_from(app.clone(), "/api/v1/catalog").await;
        assert_eq!(status, StatusCode::OK, "{catalog}");
        assert_eq!(catalog["counts"]["deliveryLedgerServices"], 1);
        assert_eq!(
            catalog["deliveryLedgerServices"]["delivery-btc"]["spec"]["asset"],
            "BTC"
        );

        let (status, detail) =
            get_json_from(app.clone(), "/api/v1/delivery-ledger-services/delivery-btc").await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        assert_eq!(
            detail["urls"]["api"],
            "delivery-btc.match-eu-1.svc.cluster.local:7500"
        );
        assert_eq!(
            detail["urls"]["raft"],
            "delivery-btc-headless.match-eu-1.svc.cluster.local:7501"
        );
        assert_eq!(
            detail["urls"]["mark"],
            "delivery-btc-mark.match-eu-1.svc.cluster.local:7505"
        );
        assert_eq!(
            detail["urls"]["console"],
            "/api/v1/delivery-ledger-services/delivery-btc/console/"
        );

        let (status, manifests) = get_json_from(
            app.clone(),
            "/api/v1/delivery-ledger-services/delivery-btc/manifests",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{manifests}");
        let items = manifests["items"].as_array().unwrap();
        for (kind, name) in [
            ("StatefulSet", "delivery-btc"),
            ("ConfigMap", "delivery-btc-contracts"),
            ("ConfigMap", "delivery-btc-workers"),
            ("Deployment", "delivery-btc-workers"),
            ("Service", "delivery-btc-mark"),
            ("PodDisruptionBudget", "delivery-btc"),
            ("NetworkPolicy", "delivery-btc"),
        ] {
            assert!(
                items
                    .iter()
                    .any(|item| item["kind"] == kind && item["metadata"]["name"] == name),
                "missing {kind}/{name}: {manifests}"
            );
        }
        let contracts = items
            .iter()
            .find(|item| item["metadata"]["name"] == "delivery-btc-contracts")
            .unwrap()["data"]["contracts.json"]
            .as_str()
            .unwrap();
        assert!(contracts.contains("\"symbolId\": 3"), "{contracts}");
        assert!(contracts.contains("\"base\": \"BTC\""), "{contracts}");
        assert!(contracts.contains("60000"), "{contracts}");

        let (status, paused) = post_json_to(
            app.clone(),
            "/api/v1/delivery-ledger-services/delivery-btc/pause",
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{paused}");
        assert_eq!(paused["paused"], true);
        let (status, manifests) = get_json_from(
            app.clone(),
            "/api/v1/delivery-ledger-services/delivery-btc/manifests",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{manifests}");
        let sts = manifests["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["kind"] == "StatefulSet")
            .unwrap();
        assert_eq!(sts["spec"]["replicas"], 0);

        let (status, resumed) = post_json_to(
            app.clone(),
            "/api/v1/delivery-ledger-services/delivery-btc/resume",
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{resumed}");
        assert_eq!(resumed["paused"], false);

        let (status, upgraded) = post_json_to(
            app.clone(),
            "/api/v1/delivery-ledger-services/delivery-btc/upgrade",
            json!({ "image": "matchengine-delivery-ledger:v2" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{upgraded}");
        assert_eq!(upgraded["previousImage"], "matchengine-delivery-ledger:v1");
        let (status, rolled) = post_json_to(
            app.clone(),
            "/api/v1/delivery-ledger-services/delivery-btc/rollback",
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{rolled}");
        assert_eq!(rolled["image"], "matchengine-delivery-ledger:v1");
        assert_eq!(
            store.snapshot().delivery_ledger_services["delivery-btc"]
                .spec
                .image,
            "matchengine-delivery-ledger:v1"
        );
    }
}
