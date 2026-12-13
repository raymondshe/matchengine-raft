//! Private match-event push socket for the spot/perp desk.
//!
//! The terminal used to re-issue `/demo/api/events` every 700 ms with the same
//! cursor while a target was idle. This socket keeps one bounded engine
//! long-poll in flight (`wait_ms=1000`) and sends a frame only when the page
//! contains events. The cursor is preserved across reconnects, so a client
//! resumes without replaying the retained window.

use std::time::Duration;

use actix_web::HttpRequest;
use actix_web::HttpResponse;
use actix_web::get;
use actix_web::web;
use actix_ws::Message;
use futures::StreamExt;
use matchengine_raft::match_result::EventId;
use serde::Deserialize;
use serde_json::json;

use crate::options_private::same_origin;
use crate::state::DemoApp;

const EVENTS_WAIT_MS: u64 = 1_000;
const EVENTS_LIMIT: usize = 500;
const MAX_EVENTS_LIMIT: usize = 1_000;
const ERROR_RETRY: Duration = Duration::from_millis(500);

#[derive(Deserialize)]
pub struct PrivateEventsQuery {
    #[serde(default, alias = "target")]
    pub product: Option<String>,
    pub after_log_index: Option<u64>,
    pub after_ordinal: Option<u32>,
    pub limit: Option<usize>,
}

#[get("/demo/api/private/events")]
pub async fn private_events(
    request: HttpRequest,
    body: web::Payload,
    app: web::Data<DemoApp>,
    query: web::Query<PrivateEventsQuery>,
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
    let limit = query
        .limit
        .unwrap_or(EVENTS_LIMIT)
        .clamp(1, MAX_EVENTS_LIMIT);
    let target = query.product.clone().unwrap_or_default();
    let (response, mut session, mut stream) = actix_ws::handle(&request, body)?;
    let app = app.clone();
    actix_web::rt::spawn(async move {
        let mut after = after;
        // A fresh subscriber starts at the retained tail. Replaying the whole
        // 32k-event window on connect was both slow and useless for a terminal
        // that only needs live events; a reconnecting cursor still catches up.
        let mut started = after.is_some();
        let mut last_error: Option<String> = None;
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
                result = app.events_with_wait(&target, after, limit, EVENTS_WAIT_MS) => {
                    match result {
                        Ok(page) => {
                            if !started {
                                let frame = json!({
                                    "type": "resync",
                                    "data": {
                                        "reason": "tail",
                                        "last_event_id": page.last_event_id,
                                        "oldest_event_id": page.oldest_event_id,
                                    },
                                })
                                .to_string();
                                if session.text(frame).await.is_err() {
                                    break;
                                }
                                after = page.last_event_id;
                                started = true;
                            } else if let (Some(cursor), Some(oldest)) =
                                (after, page.oldest_event_id)
                                && oldest > cursor
                            {
                                // The reconnect cursor fell out of retention;
                                // jump to the tail instead of replaying the whole
                                // retained window.
                                let frame = json!({
                                    "type": "resync",
                                    "data": {
                                        "reason": "trimmed",
                                        "last_event_id": page.last_event_id,
                                        "oldest_event_id": page.oldest_event_id,
                                    },
                                })
                                .to_string();
                                if session.text(frame).await.is_err() {
                                    break;
                                }
                                after = page.last_event_id;
                            } else {
                                if !page.events.is_empty() {
                                    let frame = json!({"type": "events", "data": page}).to_string();
                                    if session.text(frame).await.is_err() {
                                        break;
                                    }
                                }
                                if let Some(next) = page.next_after {
                                    after = Some(next);
                                }
                            }
                            last_error = None;
                        }
                        Err(error) => {
                            let message = format!("{}: {}", error.kind, error.message);
                            if last_error.as_deref() != Some(message.as_str()) {
                                let frame = json!({
                                    "type": "error",
                                    "error": {"kind": error.kind, "message": error.message},
                                })
                                .to_string();
                                if session.text(frame).await.is_err() {
                                    break;
                                }
                                last_error = Some(message);
                            }
                            tokio::time::sleep(ERROR_RETRY).await;
                        }
                    }
                }
            }
        }
        let _ = session.close(None).await;
    });
    Ok(response)
}
