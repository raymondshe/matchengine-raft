//! Native grid trading routes for the ForEx EUR/USD MVP.

use actix_web::HttpRequest;
use actix_web::HttpResponse;
use actix_web::get;
use actix_web::patch;
use actix_web::post;
use actix_web::web::Data;
use actix_web::web::Json;
use actix_web::web::Path;
use actix_web::web::Query;
use serde::Deserialize;

use crate::api::action_headers_ok;
use crate::api::api_error;
use crate::grid::GridActionRequest;
use crate::grid::GridCreateRequest;
use crate::grid::GridPolicyRequest;
use crate::grid::GridRiskUpdateRequest;
use crate::grid::GridTransferRequest;
use crate::state::ApiError;
use crate::state::DemoApp;
use matchengine_raft::order_book::Fixed;

#[derive(Deserialize, Default)]
pub struct GridListQuery {
    #[serde(default, alias = "product")]
    pub target: Option<String>,
    pub user_id: Option<u64>,
}

#[get("/api/v1/grids")]
pub async fn grids(app: Data<DemoApp>, query: Query<GridListQuery>) -> HttpResponse {
    match app
        .grid_list(
            query.target.as_deref().unwrap_or(""),
            query.user_id.unwrap_or(0),
        )
        .await
    {
        Ok(list) => HttpResponse::Ok().json(list),
        Err(error) => api_error(error),
    }
}

#[post("/api/v1/grids")]
pub async fn create_grid(
    app: Data<DemoApp>,
    request: HttpRequest,
    body: Json<GridCreateRequest>,
) -> HttpResponse {
    if !action_headers_ok(&request) {
        return api_error(ApiError::bad_request(
            "missing X-Demo-Action header or cross-origin request",
        ));
    }
    match app.grid_create(body.into_inner()).await {
        Ok(grid) => HttpResponse::Ok().json(grid),
        Err(error) => api_error(error),
    }
}

#[post("/api/v1/grids/policy")]
pub async fn grid_policy(
    app: Data<DemoApp>,
    request: HttpRequest,
    body: Json<GridPolicyRequest>,
) -> HttpResponse {
    if !action_headers_ok(&request) {
        return api_error(ApiError::bad_request(
            "missing X-Demo-Action header or cross-origin request",
        ));
    }
    match app.grid_set_policy(body.into_inner()).await {
        Ok(policy) => HttpResponse::Ok().json(policy),
        Err(error) => api_error(error),
    }
}

#[derive(Deserialize, Default)]
pub struct GridStrategyQuery {
    #[serde(default, alias = "product")]
    pub target: Option<String>,
    pub user_id: Option<u64>,
    pub limit: Option<u32>,
    pub before_seq: Option<u64>,
    pub before_order_id: Option<String>,
    pub before_trade_id: Option<u64>,
    pub level: Option<u32>,
    pub side: Option<String>,
    pub state: Option<String>,
    pub mark_price: Option<String>,
}

fn grid_user(query: &GridStrategyQuery) -> u64 {
    query.user_id.unwrap_or(0)
}

fn parse_before_order_id(query: &GridStrategyQuery) -> Result<Option<u128>, ApiError> {
    match query.before_order_id.as_deref().map(str::trim) {
        None | Some("") => Ok(None),
        Some(value) => value
            .parse::<u128>()
            .map(Some)
            .map_err(|_| ApiError::bad_request("before_order_id must be a decimal order id")),
    }
}

fn parse_mark_price(query: &GridStrategyQuery) -> Result<Option<Fixed>, ApiError> {
    match query.mark_price.as_deref().map(str::trim) {
        None | Some("") => Ok(None),
        Some(value) => {
            let mark = value
                .parse::<Fixed>()
                .map_err(|_| ApiError::bad_request("mark_price must be an exact decimal"))?;
            if mark <= Fixed::ZERO {
                return Err(ApiError::bad_request("mark_price must be positive"));
            }
            Ok(Some(mark))
        }
    }
}

#[get("/api/v1/grids/{strategy_id}")]
pub async fn grid_detail(
    app: Data<DemoApp>,
    path: Path<u64>,
    query: Query<GridStrategyQuery>,
) -> HttpResponse {
    match app
        .grid_detail(
            query.target.as_deref().unwrap_or(""),
            grid_user(&query),
            path.into_inner(),
        )
        .await
    {
        Ok(detail) => HttpResponse::Ok().json(detail),
        Err(error) => api_error(error),
    }
}

#[get("/api/v1/grids/{strategy_id}/levels")]
pub async fn grid_levels(
    app: Data<DemoApp>,
    path: Path<u64>,
    query: Query<GridStrategyQuery>,
) -> HttpResponse {
    match app
        .grid_levels(
            query.target.as_deref().unwrap_or(""),
            grid_user(&query),
            path.into_inner(),
        )
        .await
    {
        Ok(levels) => HttpResponse::Ok().json(levels),
        Err(error) => api_error(error),
    }
}

#[patch("/api/v1/grids/{strategy_id}")]
pub async fn grid_update_risk(
    app: Data<DemoApp>,
    request: HttpRequest,
    path: Path<u64>,
    body: Json<GridRiskUpdateRequest>,
) -> HttpResponse {
    if !action_headers_ok(&request) {
        return api_error(ApiError::bad_request(
            "missing X-Demo-Action header or cross-origin request",
        ));
    }
    let strategy_id = path.into_inner();
    let body = body.into_inner();
    let target = body.target.clone();
    match app.grid_update_risk(&target, strategy_id, body).await {
        Ok(grid) => HttpResponse::Ok().json(grid),
        Err(error) => api_error(error),
    }
}

#[get("/api/v1/grids/{strategy_id}/orders")]
pub async fn grid_orders(
    app: Data<DemoApp>,
    path: Path<u64>,
    query: Query<GridStrategyQuery>,
) -> HttpResponse {
    let before_order_id = match parse_before_order_id(&query) {
        Ok(value) => value,
        Err(error) => return api_error(error),
    };
    match app
        .grid_orders(
            query.target.as_deref().unwrap_or(""),
            grid_user(&query),
            path.into_inner(),
            query.level,
            query.side.as_deref(),
            query.state.as_deref(),
            query.before_seq,
            before_order_id,
            query.limit.unwrap_or(200) as usize,
        )
        .await
    {
        Ok(page) => HttpResponse::Ok().json(page),
        Err(error) => api_error(error),
    }
}

#[get("/api/v1/grids/{strategy_id}/fills")]
pub async fn grid_fills(
    app: Data<DemoApp>,
    path: Path<u64>,
    query: Query<GridStrategyQuery>,
) -> HttpResponse {
    match app
        .grid_fills(
            query.target.as_deref().unwrap_or(""),
            grid_user(&query),
            path.into_inner(),
            query.before_trade_id,
            query.limit.unwrap_or(200) as usize,
        )
        .await
    {
        Ok(page) => HttpResponse::Ok().json(page),
        Err(error) => api_error(error),
    }
}

#[get("/api/v1/grids/{strategy_id}/pnl")]
pub async fn grid_pnl(
    app: Data<DemoApp>,
    path: Path<u64>,
    query: Query<GridStrategyQuery>,
) -> HttpResponse {
    let mark_price = match parse_mark_price(&query) {
        Ok(value) => value,
        Err(error) => return api_error(error),
    };
    match app
        .grid_pnl(
            query.target.as_deref().unwrap_or(""),
            grid_user(&query),
            path.into_inner(),
            mark_price,
        )
        .await
    {
        Ok(pnl) => HttpResponse::Ok().json(pnl),
        Err(error) => api_error(error),
    }
}

#[get("/api/v1/grids/{strategy_id}/transfers")]
pub async fn grid_transfers(
    app: Data<DemoApp>,
    path: Path<u64>,
    query: Query<GridStrategyQuery>,
) -> HttpResponse {
    match app
        .grid_transfers(
            query.target.as_deref().unwrap_or(""),
            grid_user(&query),
            path.into_inner(),
            query.before_seq,
            query.limit.unwrap_or(100) as usize,
        )
        .await
    {
        Ok(page) => HttpResponse::Ok().json(page),
        Err(error) => api_error(error),
    }
}

#[post("/api/v1/grids/{strategy_id}/{action}")]
pub async fn grid_action(
    app: Data<DemoApp>,
    request: HttpRequest,
    path: Path<(u64, String)>,
    body: Json<GridActionRequest>,
) -> HttpResponse {
    if !action_headers_ok(&request) {
        return api_error(ApiError::bad_request(
            "missing X-Demo-Action header or cross-origin request",
        ));
    }
    let (strategy_id, action) = path.into_inner();
    let body = body.into_inner();
    let target = body.target.clone();
    match app.grid_action(&target, strategy_id, &action, body).await {
        Ok(grid) => HttpResponse::Ok().json(grid),
        Err(error) => api_error(error),
    }
}

#[post("/api/v1/grids/{strategy_id}/funds/{direction}")]
pub async fn grid_funds(
    app: Data<DemoApp>,
    request: HttpRequest,
    path: Path<(u64, String)>,
    body: Json<GridTransferRequest>,
) -> HttpResponse {
    if !action_headers_ok(&request) {
        return api_error(ApiError::bad_request(
            "missing X-Demo-Action header or cross-origin request",
        ));
    }
    let (strategy_id, direction) = path.into_inner();
    let body = body.into_inner();
    let target = body.target.clone();
    match app
        .grid_transfer(&target, strategy_id, &direction, body)
        .await
    {
        Ok(grid) => HttpResponse::Ok().json(grid),
        Err(error) => api_error(error),
    }
}
