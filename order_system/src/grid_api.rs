//! Native grid trading routes for the ForEx EUR/USD MVP.

use actix_web::HttpRequest;
use actix_web::HttpResponse;
use actix_web::get;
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
use crate::grid::GridTransferRequest;
use crate::state::ApiError;
use crate::state::DemoApp;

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
