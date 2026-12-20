//! Private match-event push socket for the spot/perp desk.
//!
//! This legacy single-purpose endpoint shares the same per-target `EventHub`
//! watcher as `/demo/api/private/stream`, so N sockets on one target still run
//! one engine `/events` long-poll and receive the same reconnect backfill.

use actix_web::HttpRequest;
use actix_web::HttpResponse;
use actix_web::routes;
use actix_web::web;
use actix_ws::CloseCode;
use actix_ws::CloseReason;
use actix_ws::Message;
use futures::StreamExt;
use matchengine_raft::match_result::EventId;
use serde::Deserialize;

use crate::event_hub::EventHub;
use crate::options_private::same_origin;
use crate::private_limits::DeskSocketInbox;
use crate::private_limits::DeskSocketTx;
use crate::private_limits::LimitReject;
use crate::private_limits::PrivateSocketLimiter;

// Shared with the event hub's full normalized event page (see private_stream).
const EVENT_QUEUE: usize = 4_096;
const EVENTS_LIMIT: usize = 500;
const MAX_EVENTS_LIMIT: usize = 1_000;

#[derive(Deserialize)]
pub struct PrivateEventsQuery {
    #[serde(default, alias = "target")]
    pub product: Option<String>,
    #[serde(default)]
    pub user_id: Option<u64>,
    pub after_log_index: Option<u64>,
    pub after_ordinal: Option<u32>,
    pub limit: Option<usize>,
}

#[routes]
#[get("/demo/api/private/events")]
#[get("/api/v1/private/events")]
pub async fn private_events(
    request: HttpRequest,
    body: web::Payload,
    event_hub: web::Data<EventHub>,
    limiter: web::Data<PrivateSocketLimiter>,
    query: web::Query<PrivateEventsQuery>,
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
    let limit = query
        .limit
        .unwrap_or(EVENTS_LIMIT)
        .clamp(1, MAX_EVENTS_LIMIT);
    let target = query.product.clone().unwrap_or_default();
    let user_id = query.user_id.unwrap_or(0);
    let lease = match limiter.acquire(user_id).await {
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
    let mut drain = limiter.drain_receiver();
    let (response, mut session, mut stream) = actix_ws::handle(&request, body)?;
    let (tx, inbox) = DeskSocketTx::channel(EVENT_QUEUE);
    let (event_key, event_id, start_watcher) =
        event_hub.subscribe(target, user_id, after, limit, tx);
    if start_watcher {
        crate::event_hub::EventHub::spawn_watch(event_hub.clone(), event_key.clone());
    }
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
                    break;
                }
                _ = drain.wait_for(|draining| *draining) => {
                    close_reason = Some((1012, "server draining; reconnect".to_string()));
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
        event_hub.unsubscribe(&event_key, event_id);
    });
    Ok(response)
}
