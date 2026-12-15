//! One private WebSocket for the terminal's spot/perp desk.
//!
//! The desk needs two push feeds for the active target: asset balances and the
//! match-event cursor. They used to be separate sockets. Multiplexing them
//! here keeps the terminal to one public `/md/ws` plus one private desk socket
//! (the options listen-key stream is a separate, mutually exclusive protocol).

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
use crate::options_private::same_origin;
use crate::private_assets::AssetHub;
use crate::private_limits::DeskSocketInbox;
use crate::private_limits::DeskSocketTx;
use crate::private_limits::LimitReject;
use crate::private_limits::PrivateSocketLimiter;

const FRAME_QUEUE: usize = 64;
const EVENTS_LIMIT: usize = 500;
const MAX_EVENTS_LIMIT: usize = 1_000;

#[derive(Deserialize)]
pub struct PrivateStreamQuery {
    #[serde(default, alias = "target")]
    pub product: Option<String>,
    #[serde(default)]
    pub user_id: Option<u64>,
    pub after_log_index: Option<u64>,
    pub after_ordinal: Option<u32>,
    pub limit: Option<usize>,
}

#[get("/demo/api/private/stream")]
pub async fn private_stream(
    request: HttpRequest,
    body: web::Payload,
    hub: web::Data<AssetHub>,
    event_hub: web::Data<EventHub>,
    limiter: web::Data<PrivateSocketLimiter>,
    query: web::Query<PrivateStreamQuery>,
) -> Result<HttpResponse, actix_web::Error> {
    if !same_origin(&request) {
        return Ok(HttpResponse::Forbidden().json(json!({"error": "cross-origin socket"})));
    }
    let after = match (query.after_log_index, query.after_ordinal) {
        (None, None) => None,
        (Some(log_index), Some(ordinal)) => Some(EventId { log_index, ordinal }),
        _ => {
            return Ok(HttpResponse::BadRequest().json(json!({
                "error": "after_log_index and after_ordinal must be provided together"
            })));
        }
    };
    let target = query.product.clone().unwrap_or_default();
    let user_id = query.user_id.unwrap_or(0);
    let limit = query
        .limit
        .unwrap_or(EVENTS_LIMIT)
        .clamp(1, MAX_EVENTS_LIMIT);
    let lease = match limiter.acquire(user_id) {
        Ok(lease) => lease,
        Err(LimitReject::PerUser) => {
            return Ok(HttpResponse::TooManyRequests()
                .insert_header(("Retry-After", "1"))
                .json(json!({"error": "per-user private stream connection limit reached"})));
        }
        Err(LimitReject::Global) => {
            return Ok(HttpResponse::ServiceUnavailable()
                .json(json!({"error": "private stream connection limit reached"})));
        }
    };
    let (response, mut session, mut stream) = actix_ws::handle(&request, body)?;
    let (tx, inbox) = DeskSocketTx::channel(FRAME_QUEUE);

    // One shared poller serves every socket for this target/user. The hub
    // immediately sends its last changed frame, then only changed frames.
    let (asset_key, asset_id) = hub.subscribe(target.clone(), user_id, tx.clone());

    // One shared event watcher per target serves every socket. The same
    // channel already carries the shared asset frames from `AssetHub`.
    let (event_key, event_id, start_watcher) =
        event_hub.subscribe(target, user_id, after, limit, tx.clone());
    if start_watcher {
        let event_hub = event_hub.clone();
        let watched = event_key.clone();
        tokio::spawn(async move {
            crate::event_hub::watch(event_hub, watched).await;
        });
    }
    drop(tx);
    let DeskSocketInbox {
        mut frames,
        mut close,
    } = inbox;

    actix_web::rt::spawn(async move {
        let _lease = lease;
        let mut close_reason = None;
        loop {
            tokio::select! {
                message = stream.next() => match message {
                    Some(Ok(Message::Ping(payload))) => {
                        if session.pong(&payload).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                },
                frame = frames.recv() => match frame {
                    Some(frame) => {
                        if session.text(frame).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                },
                changed = close.changed() => {
                    if changed.is_ok() {
                        close_reason = close.borrow().clone();
                    }
                    break;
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
        hub.unsubscribe(&asset_key, asset_id);
        event_hub.unsubscribe(&event_key, event_id);
    });
    Ok(response)
}
