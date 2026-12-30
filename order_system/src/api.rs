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

const ACTION_HEADER: &str = "x-demo-action";

#[derive(Deserialize, Default)]
pub struct ProductQuery {
    /// Target id (`product` is accepted as a legacy alias).
    #[serde(default, alias = "target")]
    pub product: Option<String>,
}

impl ProductQuery {
    fn target(&self) -> &str {
        self.product.as_deref().unwrap_or("")
    }
}

#[get("/health")]
pub async fn health() -> HttpResponse {
    HttpResponse::Ok()
        .content_type("application/json")
        .body("{\"status\":\"ok\"}")
}

#[get("/ready")]
pub async fn ready(app: Data<DemoApp>) -> HttpResponse {
    let (ready, body) = app.ready_payload();
    if ready {
        HttpResponse::Ok().json(body)
    } else {
        HttpResponse::ServiceUnavailable().json(body)
    }
}

/// Public target catalog without internal engine/ledger addresses or routing
/// metadata.
#[get("/api/v1/backends")]
pub async fn public_backends(app: Data<DemoApp>) -> HttpResponse {
    app.trigger_phase_refresh();
    match app.backends_json_public().await {
        Ok(bytes) => HttpResponse::Ok()
            .content_type("application/json")
            .body(bytes),
        Err(error) => api_error(error),
    }
}

#[derive(Deserialize, Default)]
pub struct AssetsQuery {
    /// Target id (`product` is accepted as a legacy alias).
    #[serde(default, alias = "target")]
    pub product: Option<String>,
    /// The user whose ledger balances are returned. Defaults to user 0.
    pub user_id: Option<u64>,
}

#[get("/api/v1/assets")]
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

#[post("/api/v1/wallet/transfer")]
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

#[get("/api/v1/wallet/transfers")]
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

#[get("/api/v1/perp/positions")]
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

#[derive(Deserialize, Default)]
pub struct PerpAccountQuery {
    #[serde(default, alias = "product")]
    pub target: Option<String>,
    #[serde(default, alias = "userId")]
    pub user_id: Option<u64>,
}

#[get("/api/v1/perp/account")]
pub async fn perp_account(app: Data<DemoApp>, query: Query<PerpAccountQuery>) -> HttpResponse {
    match app
        .perp_account(
            query.target.as_deref().unwrap_or(""),
            query.user_id.unwrap_or(0),
        )
        .await
    {
        Ok(account) => HttpResponse::Ok().json(account),
        Err(error) => api_error(error),
    }
}

#[post("/api/v1/perp/conditional")]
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

#[get("/api/v1/perp/conditionals")]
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

#[get("/api/v1/perp/conditionals/{order_id}")]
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

#[post("/api/v1/perp/conditionals/{order_id}/cancel")]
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

#[get("/api/v1/book")]
pub async fn book(app: Data<DemoApp>, query: Query<BookQuery>) -> HttpResponse {
    // The BFF serves at most MAX_STATE_ORDERS rows; the backend reads only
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

#[get("/api/v1/events")]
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
        .events_json_with_wait(
            query.product.as_deref().unwrap_or(""),
            after,
            limit,
            wait_ms,
        )
        .await
    {
        Ok(bytes) => HttpResponse::Ok()
            .content_type("application/json")
            .body(bytes),
        Err(error) => api_error(error),
    }
}

#[post("/api/v1/orders")]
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

#[post("/api/v1/orders/batch")]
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
#[get("/api/v1/orders/{intent_id}")]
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

#[post("/api/v1/freeze")]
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

#[post("/api/v1/orders/cancel")]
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

#[post("/api/v1/orders/cancel/batch")]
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

#[post("/api/v1/orders/amend")]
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

#[post("/api/v1/symbol")]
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

pub(crate) fn action_headers_ok(request: &HttpRequest) -> bool {
    let origin = request
        .headers()
        .get("origin")
        .map(|value| value.to_str().unwrap_or_default());
    matchengine_service::action_headers_ok(
        request.headers().get(ACTION_HEADER).is_some(),
        origin,
        request.connection_info().host(),
    )
}

pub(crate) fn api_error(error: ApiError) -> HttpResponse {
    let envelope = crate::error::ErrorEnvelope::from_api(&error);
    let mut body = envelope.json();
    if let Some(object) = body.as_object_mut() {
        object.insert(
            "error".to_string(),
            envelope.legacy_error_json(
                error.kind,
                &error.message,
                error.leader_id,
                error.leader_addr.as_deref(),
            ),
        );
    }
    let mut response = HttpResponse::build(error.status).json(body);
    crate::error::apply_retry_headers(&mut response, error.status);
    response
}
