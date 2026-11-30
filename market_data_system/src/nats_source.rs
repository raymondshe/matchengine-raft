//! Direct NATS frame source (Profile N).
//!
//! One Tokio task subscribes to `<prefix>.*` and forwards decoded wire frames
//! to the transport-neutral feed. Core NATS is at-most-once, so every disconnect,
//! reconnect, slow-consumer event and malformed frame is surfaced as a typed
//! source error. The feed then stale-s the book and asks the engine for a fresh
//! snapshot; a heartbeat alone never completes that recovery.
//!
//! The subject carries the engine's stream id (`base..base+6`), not a logical
//! stream name, so the source can reject unrelated suffixes before decoding.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use async_nats::ConnectOptions;
use async_nats::Event;
use futures_util::StreamExt;
use matchengine_raft::market_data::MarketMessage;
use matchengine_raft::market_data::request::SnapshotRequest;
use matchengine_raft::market_data::wire;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::config::NatsSpec;
use crate::source::BoxedSource;
use crate::source::Item;
use crate::source::SnapshotRequester;
use crate::source::SourceError;

/// A running NATS source for one symbol.
pub struct NatsSource {
    pub frames: BoxedSource,
    pub requester: SnapshotRequester,
}

/// Starts a NATS source for one symbol.
///
/// The task starts in the background, so an engine or NATS outage during
/// startup is retried rather than failing the whole service.
pub fn nats_source(spec: &NatsSpec, symbol_id: u32) -> NatsSource {
    let (tx, rx) = mpsc::channel(4_096);
    let (requester, requests) = SnapshotRequester::tokio_channel(symbol_id);
    let spec = spec.clone();
    tokio::spawn(run(spec, symbol_id, tx, requests));
    NatsSource {
        frames: Box::new(ReceiverStream::new(rx)),
        requester,
    }
}

async fn run(
    spec: NatsSpec,
    symbol_id: u32,
    tx: mpsc::Sender<Item>,
    mut requests: tokio::sync::mpsc::UnboundedReceiver<SnapshotRequest>,
) {
    let prefix = spec.subject_prefix.trim().trim_end_matches('.').to_string();
    let subject = format!("{prefix}.*");
    let request_subject = format!("{prefix}.snapshot.request");
    let first_stream = spec.stream_base;
    let last_stream = spec.stream_base.saturating_add(7);
    let mut backoff = Duration::from_secs(1);
    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
    let disconnected = Arc::new(AtomicBool::new(false));

    loop {
        let client = match connect_options(symbol_id, event_tx.clone(), disconnected.clone())
            .connect(&spec.url)
            .await
        {
            Ok(client) => {
                backoff = Duration::from_secs(1);
                client
            }
            Err(error) => {
                tracing::warn!(url = %spec.url, %error, "NATS source connect failed; retrying");
                if send_error(
                    &tx,
                    SourceError::reconnect("nats", format!("connect failed: {error}"))
                        .with_symbol_id(symbol_id),
                )
                .await
                {
                    return;
                }
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
        };

        let mut subscription = match client.subscribe(subject.clone()).await {
            Ok(subscription) => subscription,
            Err(error) => {
                tracing::warn!(%subject, %error, "NATS source subscribe failed; retrying");
                if send_error(
                    &tx,
                    SourceError::reconnect("nats", format!("subscribe failed: {error}"))
                        .with_symbol_id(symbol_id),
                )
                .await
                {
                    return;
                }
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
        };
        tracing::info!(
            url = %spec.url,
            %subject,
            %request_subject,
            stream_base = spec.stream_base,
            "NATS market-data source connected"
        );

        loop {
            tokio::select! {
                message = subscription.next() => {
                    let Some(message) = message else {
                        break;
                    };
                    let Some(stream) = message
                        .subject
                        .rsplit('.')
                        .next()
                        .and_then(|token| token.parse::<u16>().ok())
                    else {
                        let error = SourceError::decode(
                            "nats",
                            "market-data subject has no numeric stream id",
                        )
                        .with_symbol_id(symbol_id)
                        .into_io_error();
                        if tx.send(Err(error)).await.is_err() {
                            return;
                        }
                        continue;
                    };
                    if stream < first_stream || stream >= last_stream {
                        continue;
                    }
                    match decode_nats_frame(stream, symbol_id, &message.payload) {
                        Ok(message) => {
                            if tx.send(Ok(message)).await.is_err() {
                                return;
                            }
                        }
                        Err(error) => {
                            tracing::warn!(%stream, %error, "discarding malformed NATS market-data frame");
                            if tx.send(Err(error.into_io_error())).await.is_err() {
                                return;
                            }
                        }
                    }
                }
                Some(error) = event_rx.recv() => {
                    if tx.send(Err(error.into_io_error())).await.is_err() {
                        return;
                    }
                }
                Some(request) = requests.recv() => {
                    // Coalesce a reconnect backlog just like the Aeron source:
                    // only the newest snapshot request is useful after the
                    // transport becomes writable again.
                    let mut request = request;
                    while let Ok(newer) = requests.try_recv() {
                        request = newer;
                    }
                    if let Err(error) = client
                        .publish(request_subject.clone(), request.encode().to_vec().into())
                        .await
                    {
                        tracing::warn!(%error, "NATS snapshot request failed");
                    }
                }
            }
        }
        tracing::warn!(%subject, "NATS source subscription ended; reconnecting");
        if send_error(
            &tx,
            SourceError::reconnect("nats", "subscription ended").with_symbol_id(symbol_id),
        )
        .await
        {
            return;
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

fn connect_options(
    symbol_id: u32,
    events: mpsc::UnboundedSender<SourceError>,
    disconnected: Arc<AtomicBool>,
) -> ConnectOptions {
    ConnectOptions::new().event_callback(move |event| {
        let events = events.clone();
        let disconnected = disconnected.clone();
        async move {
            if let Some(error) = event_signal(event, symbol_id, &disconnected) {
                let _ = events.send(error);
            }
        }
    })
}

fn event_signal(event: Event, symbol_id: u32, disconnected: &AtomicBool) -> Option<SourceError> {
    match event {
        Event::Disconnected => {
            disconnected.store(true, Ordering::SeqCst);
            Some(SourceError::reconnect("nats", "disconnected").with_symbol_id(symbol_id))
        }
        Event::Connected => {
            if disconnected.swap(false, Ordering::SeqCst) {
                Some(
                    SourceError::reconnected("nats", "reconnected; snapshot required")
                        .with_symbol_id(symbol_id),
                )
            } else {
                None
            }
        }
        Event::SlowConsumer(subscription_id) => Some(
            SourceError::loss(
                "nats",
                format!("slow consumer {subscription_id}; frames were dropped"),
            )
            .with_symbol_id(symbol_id),
        ),
        Event::LameDuckMode | Event::Draining => Some(
            SourceError::reconnect("nats", "server is draining or in lame-duck mode")
                .with_symbol_id(symbol_id),
        ),
        Event::Closed => {
            Some(SourceError::loss("nats", "connection closed").with_symbol_id(symbol_id))
        }
        Event::ServerError(_) | Event::ClientError(_) => None,
    }
}

fn decode_nats_frame(
    stream: u16,
    symbol_id: u32,
    payload: &[u8],
) -> Result<MarketMessage, SourceError> {
    wire::decode(payload).map_err(|error| {
        SourceError::decode("nats", format!("stream {stream}: {error}"))
            .with_symbol_id(symbol_id)
            .with_stream_id(stream)
    })
}

/// Returns true when the feed has stopped and the task should exit.
async fn send_error(tx: &mpsc::Sender<Item>, error: SourceError) -> bool {
    tx.send(Err(error.into_io_error())).await.is_err()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::SourceErrorKind;

    #[test]
    fn reconnect_callbacks_emit_loss_and_recovery_signals() {
        let disconnected = AtomicBool::new(false);
        assert!(
            event_signal(Event::Connected, 7, &disconnected).is_none(),
            "the initial connection is not a reconnect"
        );
        let error = event_signal(Event::Disconnected, 7, &disconnected).expect("loss signal");
        assert_eq!(SourceErrorKind::Reconnect, error.kind());
        assert_eq!(Some(7), error.symbol_id());
        let error = event_signal(Event::Connected, 7, &disconnected).expect("reconnect signal");
        assert_eq!(SourceErrorKind::Reconnected, error.kind());
        assert!(event_signal(Event::Connected, 7, &disconnected).is_none());
    }

    #[test]
    fn slow_consumers_and_malformed_frames_are_explicit_losses() {
        let disconnected = AtomicBool::new(false);
        let error = event_signal(Event::SlowConsumer(9), 7, &disconnected).expect("loss signal");
        assert_eq!(SourceErrorKind::Loss, error.kind());

        let error = decode_nats_frame(2003, 7, &[1, 2, 3]).expect_err("malformed wire frame");
        assert_eq!(SourceErrorKind::Decode, error.kind());
        assert_eq!(Some(7), error.symbol_id());
        assert_eq!(Some(2003), error.stream_id());
    }
}
