//! Unified private WebSocket for spot/perp desk targets and options aliases.
//!
//! `/api/v1/private/stream`, `/private/stream` and `/ws/{listenKey}` are
//! product aliases around one handshake: an optional listen key (shared across
//! spot/perp/options) or the legacy desk `user_id`, a connect `SNAPSHOT`,
//! incremental normalized `executionReport` / `ORDER_TRADE_UPDATE` /
//! `ACCOUNT_UPDATE` / desk asset frames and cursor replay exactly once (#63f).

use actix_web::HttpRequest;
use actix_web::HttpResponse;
use actix_web::get;
use actix_web::web;
use actix_ws::CloseCode;
use actix_ws::CloseReason;
use actix_ws::Message;
use futures::StreamExt;
use matchengine_raft::match_result::EventId;
use serde::Deserialize;
use serde_json::json;

use crate::event_hub::EventHub;
use crate::freeze::Product;
use crate::grid_stream::GridStreamHub;
use crate::options_private::OptionsPrivateState;
use crate::options_private::listen_key_store_error_response;
use crate::options_private::same_origin;
use crate::private_assets::AssetHub;
use crate::private_limits::DeskSocketInbox;
use crate::private_limits::DeskSocketTx;
use crate::private_limits::LimitReject;
use crate::private_limits::PrivateSocketLimiter;
use crate::state::DemoApp;
use crate::user_data::UserDataState;

// A full 1,000-event page can normalize into up to two order-update frames
// per event plus control frames. Keep enough queue headroom that a reconnect
// is not closed as a slow consumer before the cursor-bearing events frame.
const FRAME_QUEUE: usize = 4_096;
const EVENTS_LIMIT: usize = 500;
const MAX_EVENTS_LIMIT: usize = 1_000;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |value| value.as_millis() as u64)
}

#[derive(Deserialize, Default)]
pub struct PrivateStreamQuery {
    #[serde(default, alias = "target")]
    pub product: Option<String>,
    #[serde(default, alias = "userId")]
    pub user_id: Option<u64>,
    #[serde(default, rename = "listenKey", alias = "listen_key")]
    pub listen_key: Option<String>,
    pub after_log_index: Option<u64>,
    pub after_ordinal: Option<u32>,
    #[serde(default, alias = "afterSeq", alias = "cursor")]
    pub after_seq: Option<u64>,
    pub limit: Option<usize>,
    /// A non-zero value asks the desk socket to include the additive
    /// `GRID_SNAPSHOT`/`GRID_UPDATE`/`GRID_ALERT` frames.
    pub grid: Option<u8>,
    #[serde(default, alias = "gridLimit")]
    pub grid_limit: Option<usize>,
}

struct StreamContext {
    app: web::Data<DemoApp>,
    platform: web::Data<UserDataState>,
    options: web::Data<OptionsPrivateState>,
    assets: web::Data<AssetHub>,
    events: web::Data<EventHub>,
    grid: web::Data<GridStreamHub>,
    limiter: web::Data<PrivateSocketLimiter>,
}

/// Decide whether a private stream alias belongs to the options protocol.
/// Explicit `target`/`product` values resolve through the target catalog
/// (`options` also works as a bare product name); `/private/stream` without
/// an explicit product defaults to options when an options target exists, and
/// `/api/v1/private/stream` defaults to the spot/perp desk protocol.
fn options_stream_selected(
    explicit: Option<&str>,
    backend: Option<&std::sync::Arc<crate::state::EngineBackend>>,
    default_options: bool,
    has_options_target: bool,
) -> bool {
    match explicit {
        Some(_) => match backend {
            Some(backend) => backend.product == Product::Options,
            None => explicit.is_some_and(|value| value.eq_ignore_ascii_case("options")),
        },
        None => default_options && has_options_target,
    }
}

#[allow(clippy::too_many_arguments)]
async fn route_stream(
    request: HttpRequest,
    body: web::Payload,
    query: PrivateStreamQuery,
    path_key: Option<String>,
    default_options: bool,
    ctx: StreamContext,
) -> Result<HttpResponse, actix_web::Error> {
    let explicit = query
        .product
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let backend = explicit.and_then(|target| ctx.app.backend(target).ok());
    let has_options_target = if explicit.is_none() && default_options {
        ctx.app
            .targets()
            .iter()
            .any(|backend| backend.product == Product::Options)
    } else {
        false
    };
    let use_options = options_stream_selected(
        explicit,
        backend.as_ref(),
        default_options,
        has_options_target,
    );
    let listen_key = query.listen_key.clone().or(path_key);
    if use_options {
        return crate::options_private::serve_options_stream(
            request,
            body,
            ctx.options,
            ctx.limiter,
            listen_key,
            query.after_seq,
        )
        .await;
    }
    serve_desk_stream(request, body, query, listen_key, ctx).await
}

#[allow(clippy::too_many_arguments)]
async fn serve_desk_stream(
    request: HttpRequest,
    body: web::Payload,
    query: PrivateStreamQuery,
    listen_key: Option<String>,
    ctx: StreamContext,
) -> Result<HttpResponse, actix_web::Error> {
    if !same_origin(&request) {
        return Ok(crate::error::simple_error_response(
            actix_web::http::StatusCode::FORBIDDEN,
            -1000,
            "forbidden",
            "cross-origin socket",
        ));
    }
    let after = match (query.after_log_index, query.after_ordinal) {
        (None, None) => None,
        (Some(log_index), Some(ordinal)) => Some(EventId { log_index, ordinal }),
        _ => {
            return Ok(crate::error::simple_error_response(
                actix_web::http::StatusCode::BAD_REQUEST,
                -1100,
                "bad_request",
                "after_log_index and after_ordinal must be provided together",
            ));
        }
    };
    let user_id = match listen_key.as_deref() {
        Some(key) => {
            let user = match ctx.platform.keys.validate(key).await {
                Ok(Some(user)) => user,
                Ok(None) => {
                    return Ok(crate::error::simple_error_response(
                        actix_web::http::StatusCode::UNAUTHORIZED,
                        -1125,
                        "invalid_listen_key",
                        "invalid listen key",
                    ));
                }
                Err(error) => return Ok(listen_key_store_error_response(&error)),
            };
            if let Some(requested) = query.user_id
                && requested != user
            {
                return Ok(crate::error::simple_error_response(
                    actix_web::http::StatusCode::FORBIDDEN,
                    -1000,
                    "user_mismatch",
                    "user_id does not match listenKey",
                ));
            }
            user
        }
        None => query.user_id.unwrap_or(0),
    };
    let target = query.product.clone().unwrap_or_default();
    let limit = query
        .limit
        .unwrap_or(EVENTS_LIMIT)
        .clamp(1, MAX_EVENTS_LIMIT);
    let lease = match ctx.limiter.acquire(user_id).await {
        Ok(lease) => lease,
        Err(LimitReject::PerUser) => {
            return Ok(crate::error::simple_error_response(
                actix_web::http::StatusCode::TOO_MANY_REQUESTS,
                -1003,
                "admission",
                "per-user private stream connection limit reached",
            ));
        }
        Err(LimitReject::Global) => {
            return Ok(crate::error::simple_error_response(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                -1001,
                "unavailable",
                "private stream connection limit reached",
            ));
        }
    };
    let (response, mut session, mut stream) = actix_ws::handle(&request, body)?;
    let mut drain = ctx.limiter.drain_receiver();
    let (tx, inbox) = DeskSocketTx::channel(FRAME_QUEUE);
    let key_registration = listen_key.as_ref().map(|key| {
        (
            key.clone(),
            ctx.platform.desk_keys.register(key, user_id, tx.clone()),
        )
    });

    // One shared poller serves every socket for this target/user. The hub
    // immediately sends its last changed frame, then only changed frames.
    let (asset_key, asset_id) = ctx.assets.subscribe(target.clone(), user_id, tx.clone());

    // One shared event watcher per target serves every socket. The same
    // channel already carries the shared asset frames from `AssetHub`.
    let (event_key, event_id, start_watcher) =
        ctx.events
            .subscribe(target.clone(), user_id, after, limit, tx.clone());
    if start_watcher {
        crate::event_hub::EventHub::spawn_watch(ctx.events.clone(), event_key.clone());
    }
    let grid_supported = query.grid.is_some_and(|enabled| enabled != 0)
        && ctx
            .app
            .backend(&target)
            .is_ok_and(|backend| backend.product == Product::Spot && backend.grid_ledger().is_ok());
    let grid_subscription = grid_supported.then(|| {
        ctx.grid.subscribe(
            target.clone(),
            user_id,
            query.after_seq,
            query.grid_limit.unwrap_or(500).clamp(1, 1_000),
            tx.clone(),
        )
    });
    drop(tx);
    let DeskSocketInbox {
        mut frames,
        mut close,
    } = inbox;
    let app = ctx.app.clone();
    let platform = ctx.platform.clone();
    let assets = ctx.assets.clone();
    let events = ctx.events.clone();
    let grid = ctx.grid.clone();
    let key = listen_key.clone();

    actix_web::rt::spawn(async move {
        let _lease = lease;
        // The desk SNAPSHOT is the terminal's single initial user-state read:
        // assets plus own open orders and (for perp/delivery) account/risk,
        // conditionals and transfers. Live changes then arrive as push frames
        // on this socket; no REST /state snapshot is exposed to the terminal.
        let (snapshot_assets, state_version, orders, perp) = match app
            .backend(&target)
            .ok()
            .filter(|backend| backend.product != Product::Options)
        {
            Some(backend) => {
                // Capture the event cursor before the owner-order read so
                // a concurrent event makes the snapshot conservatively
                // stale rather than silently dropping an update.
                let state_version = backend.events_version().await;
                let (assets, orders, perp) = tokio::join!(
                    app.assets(&target, user_id),
                    backend.user_open_orders(user_id),
                    backend.perp_view(user_id),
                );
                (assets.ok(), state_version, orders.ok(), perp.ok().flatten())
            }
            None => (app.assets(&target, user_id).await.ok(), None, None, None),
        };
        let mut snapshot = json!({
            "e": "SNAPSHOT",
            "E": now_ms(),
            "target": target,
            "user_id": user_id,
            "assets": snapshot_assets,
        });
        if let Some(state_version) = state_version {
            snapshot["stateVersion"] = json!({
                "log_index": state_version.log_index,
                "ordinal": state_version.ordinal,
            });
        }
        if let Some(orders) = orders {
            snapshot["orders"] = json!(
                orders
                    .into_iter()
                    .map(|order| order.projection)
                    .collect::<Vec<_>>()
            );
        }
        if let Some(perp) = perp {
            snapshot["perp"] = json!(perp);
        }
        let _ = session.text(snapshot.to_string()).await;
        let mut ping = tokio::time::interval(std::time::Duration::from_secs(180));
        let mut expiry = tokio::time::interval(std::time::Duration::from_secs(60));
        let mut close_reason = None;
        loop {
            tokio::select! {
                message = stream.next() => match message {
                    Some(Ok(Message::Ping(payload))) => {
                        if session.pong(&payload).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                },
                frame = frames.recv() => match frame {
                    Some(frame) => {
                        if session.text(frame).await.is_err() {
                            break;
                        }
                    }
                    None => {
                        // The hub closes and removes the socket, dropping the
                        // frame sender; preserve the close code/reason.
                        if let Some(reason) = close.borrow().clone() {
                            close_reason = Some(reason);
                        }
                        break;
                    }
                },
                _ = close.changed() => {
                    // The hub closes and removes the socket, dropping the
                    // watch sender. The receiver keeps the last value, so read
                    // the close reason from borrow() even when changed() is Err.
                    if let Some(reason) = close.borrow().clone() {
                        close_reason = Some(reason);
                    }
                    // Flush already-queued frames (such as listenKeyExpired)
                    // before applying the close signal.
                    while let Ok(frame) = frames.try_recv() {
                        if session.text(frame).await.is_err() {
                            break;
                        }
                    }
                    break;
                }
                _ = ping.tick() => {
                    if session.ping(b"").await.is_err() {
                        break;
                    }
                }
                _ = drain.wait_for(|draining| *draining) => {
                    close_reason = Some((1012, "server draining; reconnect".to_string()));
                    break;
                }
                _ = expiry.tick() => {
                    if let Some(key) = key.as_deref() {
                        match platform.keys.validate(key).await {
                            Ok(Some(_)) => {}
                            Ok(None) => {
                                let _ = session
                                    .text(
                                        json!({
                                            "e": "listenKeyExpired",
                                            "E": now_ms(),
                                            "u": user_id,
                                            "reason": "listen key expired",
                                        })
                                        .to_string(),
                                    )
                                    .await;
                                close_reason = Some((1000, "listen key expired".to_string()));
                                break;
                            }
                            // The shared store is unavailable: keep the socket
                            // open and retry on the next tick rather than
                            // falsely expiring a valid key.
                            Err(_) => {}
                        }
                    }
                }
            }
        }
        match close_reason {
            Some((code, reason)) => {
                let _ = session
                    .close(Some(CloseReason {
                        code: CloseCode::from(code),
                        description: Some(reason),
                    }))
                    .await;
            }
            None => {
                let _ = session.close(None).await;
            }
        }
        assets.unsubscribe(&asset_key, asset_id);
        events.unsubscribe(&event_key, event_id);
        if let Some((grid_key, grid_id)) = grid_subscription {
            grid.unsubscribe(&grid_key, grid_id);
        }
        if let Some((key, id)) = key_registration {
            platform.desk_keys.unregister(&key, id);
        }
    });
    Ok(response)
}

#[get("/api/v1/private/stream")]
#[allow(clippy::too_many_arguments)]
pub async fn private_stream(
    request: HttpRequest,
    body: web::Payload,
    query: web::Query<PrivateStreamQuery>,
    app: web::Data<DemoApp>,
    platform: web::Data<UserDataState>,
    options: web::Data<OptionsPrivateState>,
    assets: web::Data<AssetHub>,
    events: web::Data<EventHub>,
    grid: web::Data<GridStreamHub>,
    limiter: web::Data<PrivateSocketLimiter>,
) -> Result<HttpResponse, actix_web::Error> {
    route_stream(
        request,
        body,
        query.into_inner(),
        None,
        false,
        StreamContext {
            app,
            platform,
            options,
            assets,
            events,
            grid,
            limiter,
        },
    )
    .await
}

#[get("/private/stream")]
#[allow(clippy::too_many_arguments)]
pub async fn unified_private_stream(
    request: HttpRequest,
    body: web::Payload,
    query: web::Query<PrivateStreamQuery>,
    app: web::Data<DemoApp>,
    platform: web::Data<UserDataState>,
    options: web::Data<OptionsPrivateState>,
    assets: web::Data<AssetHub>,
    events: web::Data<EventHub>,
    grid: web::Data<GridStreamHub>,
    limiter: web::Data<PrivateSocketLimiter>,
) -> Result<HttpResponse, actix_web::Error> {
    route_stream(
        request,
        body,
        query.into_inner(),
        None,
        true,
        StreamContext {
            app,
            platform,
            options,
            assets,
            events,
            grid,
            limiter,
        },
    )
    .await
}

#[get("/ws/{listenKey}")]
#[allow(clippy::too_many_arguments)]
pub async fn unified_stream_alias(
    request: HttpRequest,
    body: web::Payload,
    path: web::Path<String>,
    query: web::Query<PrivateStreamQuery>,
    app: web::Data<DemoApp>,
    platform: web::Data<UserDataState>,
    options: web::Data<OptionsPrivateState>,
    assets: web::Data<AssetHub>,
    events: web::Data<EventHub>,
    grid: web::Data<GridStreamHub>,
    limiter: web::Data<PrivateSocketLimiter>,
) -> Result<HttpResponse, actix_web::Error> {
    route_stream(
        request,
        body,
        query.into_inner(),
        Some(path.into_inner()),
        true,
        StreamContext {
            app,
            platform,
            options,
            assets,
            events,
            grid,
            limiter,
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn product_aliases_select_the_options_or_desk_protocol() {
        // Explicit options product without a catalog target still routes to
        // the options worker; spot/perp product names route to the desk.
        assert!(options_stream_selected(Some("options"), None, false, false));
        assert!(!options_stream_selected(Some("spot"), None, false, false));
        assert!(!options_stream_selected(
            Some("btcusdt"),
            None,
            false,
            false
        ));
        // `/private/stream` defaults options only when an options target is
        // configured; `/api/v1/private/stream` always defaults to the desk.
        assert!(options_stream_selected(None, None, true, true));
        assert!(!options_stream_selected(None, None, true, false));
        assert!(!options_stream_selected(None, None, false, true));
    }

    #[test]
    fn frame_queue_absorbs_a_full_normalized_event_page() {
        let (tx, mut inbox) = DeskSocketTx::channel(FRAME_QUEUE);
        for index in 0..2_000 {
            assert!(tx.send(format!("update-{index}")));
        }
        assert!(tx.send("events".to_string()));
        assert!(tx.send("assets".to_string()));
        assert_eq!(inbox.frames.try_recv().unwrap(), "update-0");
    }

    #[test]
    fn query_aliases_accept_target_and_listen_key_forms() {
        let parsed: PrivateStreamQuery =
            serde_urlencoded::from_str("target=btcusdt-perp&user_id=7&listenKey=key&afterSeq=42")
                .unwrap();
        assert_eq!(parsed.product.as_deref(), Some("btcusdt-perp"));
        assert_eq!(parsed.user_id, Some(7));
        assert_eq!(parsed.listen_key.as_deref(), Some("key"));
        assert_eq!(parsed.after_seq, Some(42));
        let parsed: PrivateStreamQuery =
            serde_urlencoded::from_str("after_log_index=5&after_ordinal=2&limit=10").unwrap();
        assert_eq!(parsed.after_log_index, Some(5));
        assert_eq!(parsed.after_ordinal, Some(2));
        assert_eq!(parsed.limit, Some(10));
        let parsed: PrivateStreamQuery =
            serde_urlencoded::from_str("product=options&userId=9&listen_key=k").unwrap();
        assert_eq!(parsed.product.as_deref(), Some("options"));
        assert_eq!(parsed.user_id, Some(9));
        assert_eq!(parsed.listen_key.as_deref(), Some("k"));
        let parsed: PrivateStreamQuery =
            serde_urlencoded::from_str("target=gbpusd&user_id=7&grid=1&gridLimit=500&afterSeq=42")
                .unwrap();
        assert_eq!(parsed.grid, Some(1));
        assert_eq!(parsed.grid_limit, Some(500));
        assert_eq!(parsed.after_seq, Some(42));
    }
}
