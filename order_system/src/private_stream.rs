//! One private WebSocket for the terminal's spot/perp desk.
//!
//! The desk needs two push feeds for the active target: asset balances and the
//! match-event cursor. They used to be separate sockets. Multiplexing them
//! here keeps the terminal to one public `/md/ws` plus one private desk socket
//! (the options listen-key stream is a separate, mutually exclusive protocol).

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
use tokio::sync::mpsc;

use crate::options_private::same_origin;
use crate::state::DemoApp;

const ASSETS_INTERVAL: Duration = Duration::from_secs(1);
const EVENTS_WAIT_MS: u64 = 1_000;
const EVENTS_LIMIT: usize = 500;
const MAX_EVENTS_LIMIT: usize = 1_000;
const ERROR_RETRY: Duration = Duration::from_millis(500);
const FRAME_QUEUE: usize = 64;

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
    app: web::Data<DemoApp>,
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
    let (response, mut session, mut stream) = actix_ws::handle(&request, body)?;
    let (tx, mut rx) = mpsc::channel::<String>(FRAME_QUEUE);

    let assets_app = app.clone();
    let assets_target = target.clone();
    let assets_tx = tx.clone();
    actix_web::rt::spawn(async move {
        assets_loop(assets_app, assets_target, user_id, assets_tx).await;
    });

    let events_app = app.clone();
    let events_tx = tx.clone();
    actix_web::rt::spawn(async move {
        events_loop(events_app, target, after, limit, events_tx).await;
    });
    drop(tx);

    actix_web::rt::spawn(async move {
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
                frame = rx.recv() => match frame {
                    Some(frame) => {
                        if session.text(frame).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
        }
        let _ = session.close(None).await;
        // Dropping rx stops both producer loops on their next send.
    });
    Ok(response)
}

async fn assets_loop(
    app: web::Data<DemoApp>,
    target: String,
    user_id: u64,
    tx: mpsc::Sender<String>,
) {
    let mut ticker = tokio::time::interval(ASSETS_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_frame: Option<String> = None;
    loop {
        ticker.tick().await;
        let frame = match app.assets(&target, user_id).await {
            Ok(assets) => json!({"type": "assets", "data": assets}).to_string(),
            Err(error) => json!({
                "type": "error",
                "error": {"kind": error.kind, "message": error.message},
            })
            .to_string(),
        };
        if last_frame.as_deref() != Some(frame.as_str()) {
            if tx.send(frame.clone()).await.is_err() {
                break;
            }
            last_frame = Some(frame);
        }
    }
}

async fn events_loop(
    app: web::Data<DemoApp>,
    target: String,
    after: Option<EventId>,
    limit: usize,
    tx: mpsc::Sender<String>,
) {
    let mut after = after;
    // A fresh subscriber starts at the retained tail; a reconnecting cursor
    // catches up, and a stale cursor resyncs instead of replaying the window.
    let mut started = after.is_some();
    let mut last_error: Option<String> = None;
    loop {
        match app
            .events_with_wait(&target, after, limit, EVENTS_WAIT_MS)
            .await
        {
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
                    if tx.send(frame).await.is_err() {
                        break;
                    }
                    after = page.last_event_id;
                    started = true;
                } else if let (Some(cursor), Some(oldest)) = (after, page.oldest_event_id)
                    && oldest > cursor
                {
                    let frame = json!({
                        "type": "resync",
                        "data": {
                            "reason": "trimmed",
                            "last_event_id": page.last_event_id,
                            "oldest_event_id": page.oldest_event_id,
                        },
                    })
                    .to_string();
                    if tx.send(frame).await.is_err() {
                        break;
                    }
                    after = page.last_event_id;
                } else {
                    if !page.events.is_empty() {
                        let frame = json!({"type": "events", "data": page}).to_string();
                        if tx.send(frame).await.is_err() {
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
                    if tx.send(frame).await.is_err() {
                        break;
                    }
                    last_error = Some(message);
                }
                tokio::time::sleep(ERROR_RETRY).await;
            }
        }
    }
}
