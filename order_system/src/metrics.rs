//! Process-local Prometheus gauges for the private push hubs.

use actix_web::HttpResponse;
use actix_web::get;
use actix_web::web;

use crate::event_hub::EventHub;
use crate::private_assets::AssetHub;
use crate::private_limits::PrivateSocketLimiter;

#[get("/metrics")]
pub async fn metrics(
    asset_hub: web::Data<AssetHub>,
    event_hub: web::Data<EventHub>,
    limiter: web::Data<PrivateSocketLimiter>,
) -> HttpResponse {
    let assets = asset_hub.stats();
    let events = event_hub.stats();
    let sockets = limiter.stats();
    let body = format!(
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
         order_private_socket_rejected_per_user_total {}\n",
        assets.accounts,
        assets.subscribers,
        assets.polls_total,
        assets.changed_total,
        assets.polls_per_second,
        assets.changed_frame_ratio,
        events.targets,
        events.watching,
        events.subscribers,
        sockets.active,
        sockets.users,
        sockets.max_connections,
        sockets.max_per_user,
        sockets.rejected_global,
        sockets.rejected_per_user,
    );
    HttpResponse::Ok()
        .content_type("text/plain; version=0.0.4")
        .body(body)
}
