//! Private asset-balance push socket for the spot/perp/options desk.
//!
//! The terminal used to poll `/demo/api/assets` once per second for the
//! selected target and once per wallet account every three seconds. The BFF
//! already owns a one-second perp user-state cache, so this socket pushes the
//! same `AssetsState` snapshot from one server-side read and only sends a
//! frame when the balances change. The first frame is sent on connect; an idle
//! account then stays quiet.
//!
//! REST `/demo/api/assets` remains the fallback for clients without a socket.

use std::time::Duration;

use actix_web::HttpRequest;
use actix_web::HttpResponse;
use actix_web::get;
use actix_web::web;
use actix_ws::Message;
use futures::StreamExt;
use serde::Deserialize;
use serde_json::json;

use crate::options_private::same_origin;
use crate::state::DemoApp;

const PUSH_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Deserialize)]
pub struct PrivateAssetsQuery {
    /// Target id (the `product` alias is kept for the existing WebUI/scripts).
    #[serde(default, alias = "target")]
    pub product: Option<String>,
    #[serde(default)]
    pub user_id: Option<u64>,
}

#[get("/demo/api/private/assets")]
pub async fn private_assets(
    request: HttpRequest,
    body: web::Payload,
    app: web::Data<DemoApp>,
    query: web::Query<PrivateAssetsQuery>,
) -> Result<HttpResponse, actix_web::Error> {
    if !same_origin(&request) {
        return Ok(HttpResponse::Forbidden().json(json!({"error": "cross-origin socket"})));
    }
    let target = query.product.clone().unwrap_or_default();
    let user_id = query.user_id.unwrap_or(0);
    let (response, mut session, mut stream) = actix_ws::handle(&request, body)?;
    let app = app.clone();
    actix_web::rt::spawn(async move {
        let mut ticker = tokio::time::interval(PUSH_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_frame: Option<String> = None;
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
                _ = ticker.tick() => {
                    let frame = match app.assets(&target, user_id).await {
                        Ok(assets) => json!({"type": "assets", "data": assets}).to_string(),
                        Err(error) => json!({
                            "type": "error",
                            "error": {"kind": error.kind, "message": error.message},
                        })
                        .to_string(),
                    };
                    if last_frame.as_deref() != Some(frame.as_str()) {
                        if session.text(frame.clone()).await.is_err() {
                            break;
                        }
                        last_frame = Some(frame);
                    }
                }
            }
        }
        let _ = session.close(None).await;
    });
    Ok(response)
}
