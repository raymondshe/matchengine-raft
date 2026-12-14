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
use actix_ws::Message;
use futures::StreamExt;
use matchengine_raft::match_result::EventId;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;

use crate::event_hub::EventHub;
use crate::options_private::same_origin;
use crate::private_assets::AssetHub;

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

    // One shared poller serves every socket for this target/user. The hub
    // immediately sends its last changed frame, then only changed frames.
    let (asset_key, asset_id) = hub.subscribe(target.clone(), user_id, tx.clone());

    // One shared event watcher per target serves every socket. The same
    // channel already carries the shared asset frames from `AssetHub`.
    let (event_key, event_id, start_watcher) =
        event_hub.subscribe(target, after, limit, tx.clone());
    if start_watcher {
        let event_hub = event_hub.clone();
        let watched = event_key.clone();
        tokio::spawn(async move {
            crate::event_hub::watch(event_hub, watched).await;
        });
    }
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
        hub.unsubscribe(&asset_key, asset_id);
        event_hub.unsubscribe(&event_key, event_id);
    });
    Ok(response)
}
