//! Process-local Prometheus metrics for the private push hubs and per-hop latency summaries.

use std::fmt::Write as _;

use actix_web::HttpResponse;
use actix_web::get;
use actix_web::web;

use crate::event_hub::EventHub;
use crate::grid_stream::GridStreamHub;
use crate::load_shed::LoadShed;
use crate::private_assets::AssetHub;
use crate::private_limits::PrivateSocketLimiter;
use crate::state::DemoApp;
use crate::user_data::UserDataState;

#[get("/metrics")]
pub async fn metrics(
    app: web::Data<DemoApp>,
    asset_hub: web::Data<AssetHub>,
    event_hub: web::Data<EventHub>,
    grid_hub: web::Data<GridStreamHub>,
    limiter: web::Data<PrivateSocketLimiter>,
    load_shed: web::Data<LoadShed>,
    user_data: web::Data<UserDataState>,
) -> HttpResponse {
    let assets = asset_hub.stats();
    let events = event_hub.stats();
    let grids = grid_hub.stats();
    let sockets = limiter.stats();
    let shed = load_shed.stats();
    let health = app.health_state();
    let listen_keys = &user_data.keys;
    let nats_backend = u8::from(listen_keys.backend_name() == "nats");
    let local_backend = u8::from(listen_keys.backend_name() == "local");
    let rate = app.rate_limiter();
    let rate_nats = u8::from(rate.backend_name() == "nats");
    let rate_local = u8::from(rate.backend_name() == "local");
    let rate_degraded = rate.degraded_count();
    let socket_shared_nats = u8::from(limiter.backend_name() == "nats");
    let socket_shared_local = u8::from(limiter.backend_name() == "local");
    let socket_shared_degraded = sockets.shared_degraded;
    let targets = app.target_count();
    let mut body = format!(
        "# HELP order_private_asset_accounts Distinct (target, user) accounts with an asset socket.\n\
         # TYPE order_private_asset_accounts gauge\n\
         order_private_asset_accounts {}\n\
         # HELP order_private_asset_subscribers Registered asset push sockets.\n\
         # TYPE order_private_asset_subscribers gauge\n\
         order_private_asset_subscribers {}\n\
         # HELP order_private_asset_polls_total Shared asset polls executed.\n\
         # TYPE order_private_asset_polls_total counter\n\
         order_private_asset_polls_total {}\n\
         # HELP order_private_asset_changed_total Shared asset polls that produced a changed frame.\n\
         # TYPE order_private_asset_changed_total counter\n\
         order_private_asset_changed_total {}\n\
         # HELP order_private_asset_polls_per_second Average shared asset polls per second.\n\
         # TYPE order_private_asset_polls_per_second gauge\n\
         order_private_asset_polls_per_second {:.4}\n\
         # HELP order_private_asset_changed_frame_ratio Fraction of shared asset polls that changed.\n\
         # TYPE order_private_asset_changed_frame_ratio gauge\n\
         order_private_asset_changed_frame_ratio {:.4}\n\
         # HELP order_private_event_targets Targets retained by the shared match-event hub.\n\
         # TYPE order_private_event_targets gauge\n\
         order_private_event_targets {}\n\
         # HELP order_private_event_watchers Active per-target engine /events watchers.\n\
         # TYPE order_private_event_watchers gauge\n\
         order_private_event_watchers {}\n\
         # HELP order_private_event_subscribers Registered match-event push sockets.\n\
         # TYPE order_private_event_subscribers gauge\n\
         order_private_event_subscribers {}\n\
         # HELP order_private_grid_accounts Distinct (target, user) grid-stream keys retained.\n\
         # TYPE order_private_grid_accounts gauge\n\
         order_private_grid_accounts {}\n\
         # HELP order_private_grid_subscribers Registered grid-stream push sockets.\n\
         # TYPE order_private_grid_subscribers gauge\n\
         order_private_grid_subscribers {}\n\
         # HELP order_private_grid_polls_total Shared grid-stream ledger polls executed.\n\
         # TYPE order_private_grid_polls_total counter\n\
         order_private_grid_polls_total {}\n\
         # HELP order_private_grid_frames_total Grid snapshot/update/alert frames emitted.\n\
         # TYPE order_private_grid_frames_total counter\n\
         order_private_grid_frames_total {}\n\
         # HELP order_private_sockets Active private WebSocket connections.\n\
         # TYPE order_private_sockets gauge\n\
         order_private_sockets {}\n\
         # HELP order_private_socket_users Distinct users holding private sockets.\n\
         # TYPE order_private_socket_users gauge\n\
         order_private_socket_users {}\n\
         # HELP order_private_socket_max_connections Admission ceiling per replica.\n\
         # TYPE order_private_socket_max_connections gauge\n\
         order_private_socket_max_connections {}\n\
         # HELP order_private_socket_max_per_user Admission ceiling per user.\n\
         # TYPE order_private_socket_max_per_user gauge\n\
         order_private_socket_max_per_user {}\n\
         # HELP order_private_socket_rejected_global_total Private handshakes rejected by the replica cap.\n\
         # TYPE order_private_socket_rejected_global_total counter\n\
         order_private_socket_rejected_global_total {}\n\
         # HELP order_private_socket_rejected_per_user_total Private handshakes rejected by the per-user cap.\n\
         # TYPE order_private_socket_rejected_per_user_total counter\n\
         order_private_socket_rejected_per_user_total {}\n\
         # HELP order_private_socket_shared_cap_backend Active shared per-user socket-cap backend (1 = active).\n\
         # TYPE order_private_socket_shared_cap_backend gauge\n\
         order_private_socket_shared_cap_backend{{backend=\"nats\"}} {}\n\
         order_private_socket_shared_cap_backend{{backend=\"local\"}} {}\n\
         # HELP order_private_socket_shared_cap_degraded_total Shared socket-cap operations that fell back to the per-replica per-user cap.\n\
         # TYPE order_private_socket_shared_cap_degraded_total counter\n\
         order_private_socket_shared_cap_degraded_total {}\n\
         # HELP order_targets Configured order-system targets.\n\
         # TYPE order_targets gauge\n\
         order_targets {}\n\
         # HELP order_health_ready Whether the BFF is ready to serve traffic.\n\
         # TYPE order_health_ready gauge\n\
         order_health_ready {}\n\
         # HELP order_draining Whether graceful drain has started.\n\
         # TYPE order_draining gauge\n\
         order_draining {}\n\
         # HELP order_http_rejected_draining_total Non-probe requests rejected with 503 draining.\n\
         # TYPE order_http_rejected_draining_total counter\n\
         order_http_rejected_draining_total {}\n\
         # HELP order_private_socket_drain_total Private sockets closed with 1012 during drain.\n\
         # TYPE order_private_socket_drain_total counter\n\
         order_private_socket_drain_total {}\n\
         # HELP order_listen_key_backend Active shared listen-key backend (1 = active).\n\
         # TYPE order_listen_key_backend gauge\n\
         order_listen_key_backend{{backend=\"nats\"}} {}\n\
         order_listen_key_backend{{backend=\"local\"}} {}\n\
         # HELP order_listen_key_errors_total Shared listen-key store operation failures.\n\
         # TYPE order_listen_key_errors_total counter\n\
         order_listen_key_errors_total {}\n\
         # HELP order_rate_limit_backend Active shared rate-limit backend (1 = active).\n\
         # TYPE order_rate_limit_backend gauge\n\
         order_rate_limit_backend{{backend=\"nats\"}} {}\n\
         order_rate_limit_backend{{backend=\"local\"}} {}\n\
         # HELP order_rate_limit_degraded_total Shared rate-limit operations that fell back to the per-replica safety cap.\n\
         # TYPE order_rate_limit_degraded_total counter\n\
         order_rate_limit_degraded_total {}\n\
         # HELP order_http_inflight_requests Non-probe HTTP requests currently executing.\n\
         # TYPE order_http_inflight_requests gauge\n\
         order_http_inflight_requests {}\n\
         # HELP order_http_peak_inflight_requests Peak non-probe HTTP requests in flight.\n\
         # TYPE order_http_peak_inflight_requests gauge\n\
         order_http_peak_inflight_requests {}\n\
         # HELP order_http_max_inflight_requests Configured in-flight request ceiling (0 = unlimited).\n\
         # TYPE order_http_max_inflight_requests gauge\n\
         order_http_max_inflight_requests {}\n\
         # HELP order_http_admitted_requests_total Non-probe HTTP requests admitted.\n\
         # TYPE order_http_admitted_requests_total counter\n\
         order_http_admitted_requests_total {}\n\
         # HELP order_http_shed_requests_total Requests shed with 503 overloaded.\n\
         # TYPE order_http_shed_requests_total counter\n\
         order_http_shed_requests_total {}\n",
        assets.accounts,
        assets.subscribers,
        assets.polls_total,
        assets.changed_total,
        assets.polls_per_second,
        assets.changed_frame_ratio,
        events.targets,
        events.watching,
        events.subscribers,
        grids.accounts,
        grids.subscribers,
        grids.polls,
        grids.frames,
        sockets.active,
        sockets.users,
        sockets.max_connections,
        sockets.max_per_user,
        sockets.rejected_global,
        sockets.rejected_per_user,
        socket_shared_nats,
        socket_shared_local,
        socket_shared_degraded,
        targets,
        u8::from(health.ready()),
        u8::from(health.is_draining()),
        health.draining_rejections(),
        health.drained_sockets(),
        nats_backend,
        local_backend,
        listen_keys.error_count(),
        rate_nats,
        rate_local,
        rate_degraded,
        shed.inflight,
        shed.peak,
        shed.limit,
        shed.admitted,
        shed.rejected,
    );
    let latency = app.latency().summary();
    body.push_str(
        "# HELP order_latency_nanoseconds Per-hop latency quantile estimate in nanoseconds.\n\
         # TYPE order_latency_nanoseconds gauge\n\
         # HELP order_latency_max_nanoseconds Per-hop maximum recorded latency in nanoseconds.\n\
         # TYPE order_latency_max_nanoseconds gauge\n\
         # HELP order_latency_count_total Per-hop latency observation count.\n\
         # TYPE order_latency_count_total counter\n",
    );
    for (hop, summary) in &latency.hops {
        for (quantile, value) in [
            ("0.5", summary.p50_ns),
            ("0.9", summary.p90_ns),
            ("0.99", summary.p99_ns),
            ("0.999", summary.p999_ns),
        ] {
            let _ = writeln!(
                body,
                "order_latency_nanoseconds{{hop=\"{hop}\",quantile=\"{quantile}\"}} {value}"
            );
        }
        let _ = writeln!(
            body,
            "order_latency_max_nanoseconds{{hop=\"{hop}\"}} {}",
            summary.max_ns
        );
        let _ = writeln!(
            body,
            "order_latency_count_total{{hop=\"{hop}\"}} {}",
            summary.count
        );
    }
    HttpResponse::Ok()
        .content_type("text/plain; version=0.0.4")
        .body(body)
}

/// Full per-hop latency bucket snapshot for interval diffs.
#[get("/latency/status")]
pub async fn latency_status(app: web::Data<DemoApp>) -> HttpResponse {
    HttpResponse::Ok().json(app.latency().snapshot())
}
