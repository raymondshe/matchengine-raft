use actix_web::HttpRequest;
use actix_web::HttpResponse;
use actix_web::get;
use actix_web::post;
use actix_web::web::Data;
use actix_web::web::Json;
use actix_web::web::Path;
use actix_web::web::Query;
use serde::Deserialize;

use matchengine_raft::match_result::EventId;
use matchengine_raft::network::api::MAX_EVENTS_PAGE;
use matchengine_raft::order_book::SymbolConfig;

use crate::state::AmendTicket;
use crate::state::ApiError;
use crate::state::BatchCancelTicket;
use crate::state::CancelTicket;
use crate::state::ConditionalTicket;
use crate::state::DemoApp;
use crate::state::MAX_STATE_ORDERS;
use crate::state::PlaceBatchTicket;
use crate::state::PlaceOutcome;
use crate::state::PlaceTicket;
use crate::state::WalletTransferTicket;

const INDEX_HTML: &str = include_str!("../web/index.html");
const APP_JS: &str = include_str!("../web/app.js");
const APP_CSS: &str = concat!(
    include_str!("../../match_engine/web/console/app.css"),
    "\n",
    include_str!("../web/app.css")
);

const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; \
                   connect-src 'self'; img-src 'self' data:; base-uri 'none'; \
                   form-action 'self'; frame-ancestors 'none'";
const ACTION_HEADER: &str = "x-demo-action";

#[get("/")]
pub async fn redirect() -> HttpResponse {
    HttpResponse::Found()
        .insert_header(("Location", "/demo/"))
        .finish()
}

#[get("/demo")]
pub async fn redirect_demo() -> HttpResponse {
    HttpResponse::Found()
        .insert_header(("Location", "/demo/"))
        .finish()
}

#[get("/demo/")]
pub async fn index() -> HttpResponse {
    asset("text/html; charset=utf-8", INDEX_HTML)
}

#[get("/demo/app.js")]
pub async fn js() -> HttpResponse {
    asset("application/javascript; charset=utf-8", APP_JS)
}

#[get("/demo/app.css")]
pub async fn css() -> HttpResponse {
    asset("text/css; charset=utf-8", APP_CSS)
}

#[derive(Deserialize, Default)]
pub struct ProductQuery {
    /// Target id. The query key remains `product` for compatibility with the
    /// existing WebUI and scripts.
    #[serde(default, alias = "target")]
    pub product: Option<String>,
}

impl ProductQuery {
    fn target(&self) -> &str {
        self.product.as_deref().unwrap_or("")
    }
}

#[derive(Deserialize, Default)]
pub struct StateQuery {
    #[serde(default, alias = "target")]
    pub product: Option<String>,
    pub depth: Option<usize>,
    /// When present, the response contains only this user's orders/stops.
    /// Omitted for the standalone demo desk, which intentionally shows all users.
    pub user_id: Option<u64>,
    /// Include the full target catalog (`backends`). Defaults to `true` for the
    /// WebUI and scripts. The React terminal fetches `/demo/api/backends` once
    /// and sends `include_backends=false` on the one-second state poll, so the
    /// ~100 KB catalog is not serialized on every poll.
    pub include_backends: Option<bool>,
}

#[get("/health")]
pub async fn health() -> HttpResponse {
    HttpResponse::Ok().json(serde_json::json!({"status": "ok"}))
}

#[get("/ready")]
pub async fn ready(app: Data<DemoApp>) -> HttpResponse {
    let configured = app.backends();
    if configured.targets.is_empty() {
        return HttpResponse::ServiceUnavailable().json(serde_json::json!({"ready": false}));
    }
    HttpResponse::Ok().json(serde_json::json!({"ready": true, "targets": configured.targets.len()}))
}

#[get("/demo/api/backends")]
pub async fn backends(app: Data<DemoApp>) -> HttpResponse {
    app.refresh_effective_phases().await;
    HttpResponse::Ok().json(app.backends())
}

#[get("/demo/api/target-phases")]
pub async fn target_phases(app: Data<DemoApp>) -> HttpResponse {
    app.refresh_effective_phases().await;
    HttpResponse::Ok().json(app.target_phases())
}

#[get("/demo/api/state")]
pub async fn state(app: Data<DemoApp>, query: Query<StateQuery>) -> HttpResponse {
    let target = query.product.as_deref().unwrap_or("");
    match app
        .state(
            target,
            query.depth.unwrap_or(20),
            query.user_id,
            query.include_backends.unwrap_or(true),
        )
        .await
    {
        Ok(state) => HttpResponse::Ok().json(state),
        Err(error) => api_error(error),
    }
}

#[derive(Deserialize, Default)]
pub struct AssetsQuery {
    /// Target id (the `product` alias is kept for the existing WebUI/scripts).
    #[serde(default, alias = "target")]
    pub product: Option<String>,
    /// The user whose ledger balances are returned. Defaults to user 0.
    pub user_id: Option<u64>,
}

#[get("/demo/api/assets")]
pub async fn assets(app: Data<DemoApp>, query: Query<AssetsQuery>) -> HttpResponse {
    match app
        .assets(
            query.product.as_deref().unwrap_or(""),
            query.user_id.unwrap_or(0),
        )
        .await
    {
        Ok(body) => HttpResponse::Ok().json(body),
        Err(error) => api_error(error),
    }
}

#[post("/demo/api/wallet/transfer")]
pub async fn wallet_transfer(
    app: Data<DemoApp>,
    request: HttpRequest,
    body: Json<WalletTransferTicket>,
) -> HttpResponse {
    if !action_headers_ok(&request) {
        return api_error(ApiError::bad_request(
            "missing X-Demo-Action header or cross-origin request",
        ));
    }
    match app.wallet_transfer(body.into_inner()).await {
        Ok(result) => HttpResponse::Accepted().json(result),
        Err(error) => api_error(error),
    }
}

#[derive(Deserialize, Default)]
pub struct WalletTransfersQuery {
    #[serde(default, alias = "product")]
    pub target: Option<String>,
    pub user_id: Option<u64>,
    pub limit: Option<usize>,
}

#[get("/demo/api/wallet/transfers")]
pub async fn wallet_transfers(
    app: Data<DemoApp>,
    query: Query<WalletTransfersQuery>,
) -> HttpResponse {
    match app
        .wallet_transfers(
            query.target.as_deref().unwrap_or(""),
            query.user_id.unwrap_or(0),
            query.limit.unwrap_or(32),
        )
        .await
    {
        Ok(transfers) => HttpResponse::Ok().json(transfers),
        Err(error) => api_error(error),
    }
}

#[derive(Deserialize, Default)]
pub struct PerpPositionsQuery {
    #[serde(default, alias = "product")]
    pub target: Option<String>,
    pub user_id: Option<u64>,
}

#[get("/demo/api/perp/positions")]
pub async fn perp_positions(app: Data<DemoApp>, query: Query<PerpPositionsQuery>) -> HttpResponse {
    match app
        .perp_positions(
            query.target.as_deref().unwrap_or(""),
            query.user_id.unwrap_or(0),
        )
        .await
    {
        Ok(positions) => HttpResponse::Ok().json(positions),
        Err(error) => api_error(error),
    }
}

#[post("/demo/api/perp/conditional")]
pub async fn place_conditional(
    app: Data<DemoApp>,
    request: HttpRequest,
    body: Json<ConditionalTicket>,
) -> HttpResponse {
    if !action_headers_ok(&request) {
        return api_error(ApiError::bad_request(
            "missing X-Demo-Action header or cross-origin request",
        ));
    }
    match app.place_conditional(body.into_inner()).await {
        Ok(result) => HttpResponse::Accepted()
            .insert_header(("Retry-After", "1"))
            .insert_header(("Location", result.status_url.clone()))
            .json(result),
        Err(error) => api_error(error),
    }
}

#[derive(Deserialize, Default)]
pub struct ConditionalQuery {
    #[serde(default, alias = "product")]
    pub target: Option<String>,
    pub user_id: Option<u64>,
    pub limit: Option<usize>,
}

#[get("/demo/api/perp/conditionals")]
pub async fn perp_conditionals(app: Data<DemoApp>, query: Query<ConditionalQuery>) -> HttpResponse {
    match app
        .perp_conditionals(
            query.target.as_deref().unwrap_or(""),
            query.user_id.unwrap_or(0),
            query.limit.unwrap_or(64),
        )
        .await
    {
        Ok(conditionals) => HttpResponse::Ok().json(conditionals),
        Err(error) => api_error(error),
    }
}

#[get("/demo/api/perp/conditionals/{order_id}")]
pub async fn perp_conditional(
    app: Data<DemoApp>,
    order_id: Path<String>,
    query: Query<ConditionalQuery>,
) -> HttpResponse {
    let Ok(order_id) = order_id.into_inner().parse::<u128>() else {
        return api_error(ApiError::bad_request("invalid conditional id"));
    };
    match app
        .perp_conditional(query.target.as_deref().unwrap_or(""), order_id)
        .await
    {
        Ok(Some(conditional)) => HttpResponse::Ok().json(conditional),
        Ok(None) => api_error(ApiError::new(
            actix_web::http::StatusCode::NOT_FOUND,
            "conditional_not_found",
            "perp conditional is not known to the ledger",
        )),
        Err(error) => api_error(error),
    }
}

#[post("/demo/api/perp/conditionals/{order_id}/cancel")]
pub async fn cancel_perp_conditional(
    app: Data<DemoApp>,
    request: HttpRequest,
    order_id: Path<String>,
    query: Query<ConditionalQuery>,
) -> HttpResponse {
    if !action_headers_ok(&request) {
        return api_error(ApiError::bad_request(
            "missing X-Demo-Action header or cross-origin request",
        ));
    }
    let Ok(order_id) = order_id.into_inner().parse::<u128>() else {
        return api_error(ApiError::bad_request("invalid conditional id"));
    };
    let Some(user_id) = query.user_id else {
        return api_error(ApiError::bad_request("user_id is required"));
    };
    match app
        .cancel_perp_conditional(query.target.as_deref().unwrap_or(""), user_id, order_id)
        .await
    {
        Ok(conditional) => HttpResponse::Ok().json(conditional),
        Err(error) => api_error(error),
    }
}

#[derive(Deserialize, Default)]
pub struct BookQuery {
    #[serde(default, alias = "target")]
    pub product: Option<String>,
    pub limit: Option<usize>,
}

#[get("/demo/api/book")]
pub async fn book(app: Data<DemoApp>, query: Query<BookQuery>) -> HttpResponse {
    // The demo serves at most MAX_STATE_ORDERS rows; the backend reads only
    // those bounded side/stop pages.
    let limit = query
        .limit
        .unwrap_or(MAX_STATE_ORDERS)
        .min(MAX_STATE_ORDERS);
    if limit == 0 {
        return api_error(ApiError::bad_request("limit must be at least 1"));
    }
    match app
        .book(query.product.as_deref().unwrap_or(""), limit)
        .await
    {
        Ok(book) => HttpResponse::Ok().json(book),
        Err(error) => api_error(error),
    }
}

#[derive(Deserialize)]
pub struct EventsQuery {
    #[serde(default, alias = "target")]
    pub product: Option<String>,
    pub after_log_index: Option<u64>,
    pub after_ordinal: Option<u32>,
    pub limit: Option<usize>,
    /// Bounded engine long-poll. 0 (default) returns an empty page immediately.
    pub wait_ms: Option<u64>,
}

#[get("/demo/api/events")]
pub async fn events(app: Data<DemoApp>, query: Query<EventsQuery>) -> HttpResponse {
    let after = match (query.after_log_index, query.after_ordinal) {
        (None, None) => None,
        (Some(log_index), Some(ordinal)) => Some(EventId { log_index, ordinal }),
        _ => {
            return api_error(ApiError::bad_request(
                "after_log_index and after_ordinal must be provided together",
            ));
        }
    };
    let limit = query.limit.unwrap_or(crate::state::DEFAULT_EVENTS_LIMIT);
    if !(1..=MAX_EVENTS_PAGE).contains(&limit) {
        return api_error(ApiError::bad_request(format!(
            "limit must be 1..={MAX_EVENTS_PAGE}"
        )));
    }
    let wait_ms = query.wait_ms.unwrap_or(0);
    if wait_ms > 1_000 {
        return api_error(ApiError::bad_request("wait_ms must be 0..=1000"));
    }
    match app
        .events_with_wait(
            query.product.as_deref().unwrap_or(""),
            after,
            limit,
            wait_ms,
        )
        .await
    {
        Ok(page) => HttpResponse::Ok().json(page),
        Err(error) => api_error(error),
    }
}

#[post("/demo/api/orders")]
pub async fn place(
    app: Data<DemoApp>,
    request: HttpRequest,
    body: Json<PlaceTicket>,
) -> HttpResponse {
    if !action_headers_ok(&request) {
        return api_error(ApiError::bad_request(
            "missing X-Demo-Action header or cross-origin request",
        ));
    }
    match app.place(body.into_inner()).await {
        Ok(PlaceOutcome::Accepted(result)) => HttpResponse::Ok().json(result),
        Ok(PlaceOutcome::Pending(pending)) => HttpResponse::Accepted()
            .insert_header(("Retry-After", "1"))
            .insert_header(("Location", pending.status_url.clone()))
            .json(pending),
        Err(error) => api_error(error),
    }
}

#[post("/demo/api/orders/batch")]
pub async fn place_batch(
    app: Data<DemoApp>,
    request: HttpRequest,
    body: Json<PlaceBatchTicket>,
) -> HttpResponse {
    if !action_headers_ok(&request) {
        return api_error(ApiError::bad_request(
            "missing X-Demo-Action header or cross-origin request",
        ));
    }
    match app.place_batch(body.into_inner()).await {
        Ok(result) => HttpResponse::Ok().json(result),
        Err(error) => api_error(error),
    }
}

/// Poll the durable ledger intent when a place returned `202`. The ledger is
/// the authority, so this works even if the BFF that submitted the order is
/// gone or the client reconnects to another replica.
#[get("/demo/api/orders/{intent_id}")]
pub async fn order_status(
    app: Data<DemoApp>,
    intent_id: Path<String>,
    query: Query<ProductQuery>,
) -> HttpResponse {
    let Ok(intent_id) = intent_id.into_inner().parse::<u128>() else {
        return api_error(ApiError::bad_request("invalid intent id"));
    };
    match app.order_status(query.target(), intent_id).await {
        Ok(status) => HttpResponse::Ok().json(status),
        Err(error) => api_error(error),
    }
}

#[post("/demo/api/freeze")]
pub async fn freeze_preview(
    app: Data<DemoApp>,
    request: HttpRequest,
    body: Json<PlaceTicket>,
) -> HttpResponse {
    if !action_headers_ok(&request) {
        return api_error(ApiError::bad_request(
            "missing X-Demo-Action header or cross-origin request",
        ));
    }
    match app.preview_freeze(body.into_inner()).await {
        Ok(preview) => HttpResponse::Ok().json(preview),
        Err(error) => api_error(error),
    }
}

#[post("/demo/api/orders/cancel")]
pub async fn cancel(
    app: Data<DemoApp>,
    request: HttpRequest,
    body: Json<CancelTicket>,
) -> HttpResponse {
    if !action_headers_ok(&request) {
        return api_error(ApiError::bad_request(
            "missing X-Demo-Action header or cross-origin request",
        ));
    }
    match app.cancel(body.into_inner()).await {
        Ok(result) => HttpResponse::Ok().json(result),
        Err(error) => api_error(error),
    }
}

#[post("/demo/api/orders/cancel/batch")]
pub async fn cancel_batch(
    app: Data<DemoApp>,
    request: HttpRequest,
    body: Json<BatchCancelTicket>,
) -> HttpResponse {
    if !action_headers_ok(&request) {
        return api_error(ApiError::bad_request(
            "missing X-Demo-Action header or cross-origin request",
        ));
    }
    match app.cancel_batch(body.into_inner()).await {
        Ok(result) => HttpResponse::Ok().json(result),
        Err(error) => api_error(error),
    }
}

#[post("/demo/api/orders/amend")]
pub async fn amend(
    app: Data<DemoApp>,
    request: HttpRequest,
    body: Json<AmendTicket>,
) -> HttpResponse {
    if !action_headers_ok(&request) {
        return api_error(ApiError::bad_request(
            "missing X-Demo-Action header or cross-origin request",
        ));
    }
    match app.amend(body.into_inner()).await {
        Ok(result) => HttpResponse::Ok().json(result),
        Err(error) => api_error(error),
    }
}

#[post("/demo/api/symbol")]
pub async fn configure_symbol(
    app: Data<DemoApp>,
    request: HttpRequest,
    query: Query<ProductQuery>,
    body: Json<SymbolConfig>,
) -> HttpResponse {
    if !action_headers_ok(&request) {
        return api_error(ApiError::bad_request(
            "missing X-Demo-Action header or cross-origin request",
        ));
    }
    match app
        .configure_symbol(query.target(), body.into_inner())
        .await
    {
        Ok(result) => HttpResponse::Ok().json(result),
        Err(error) => api_error(error),
    }
}

fn action_headers_ok(request: &HttpRequest) -> bool {
    if request.headers().get(ACTION_HEADER).is_none() {
        return false;
    }
    if let Some(origin) = request.headers().get("origin") {
        let origin = origin.to_str().unwrap_or_default();
        let origin_host = origin
            .split_once("://")
            .map(|(_, rest)| rest.split('/').next().unwrap_or(rest))
            .unwrap_or(origin);
        let host = request.connection_info().host().to_string();
        if origin_host != host {
            return false;
        }
    }
    true
}

pub(crate) fn api_error(error: ApiError) -> HttpResponse {
    HttpResponse::build(error.status).json(serde_json::json!({
        "error": {
            "kind": error.kind,
            "message": error.message,
            "leader_id": error.leader_id,
            "leader_addr": error.leader_addr,
        }
    }))
}

fn asset(content_type: &'static str, body: &'static str) -> HttpResponse {
    HttpResponse::Ok()
        .content_type(content_type)
        .insert_header(("Content-Security-Policy", CSP))
        .insert_header(("X-Content-Type-Options", "nosniff"))
        .insert_header(("Referrer-Policy", "no-referrer"))
        .insert_header(("Cache-Control", "no-cache"))
        .body(body)
}
