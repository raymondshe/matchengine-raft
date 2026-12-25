//! Public perpetual index/mark stream.
//!
//! `perp-mark` publishes the private risk observation over NATS (primary) and
//! HTTP (synchronous fallback). This task subscribes to the subject, keeps the
//! latest `MarkPriceView` for subscribe-time snapshots and fans a Binance-style
//! `markPriceUpdate` out to `<symbol>@markPrice` and `<symbol>@markPrice@1s`.
//! When the subject goes quiet it falls back to polling the HTTP API and marks
//! the view unhealthy if neither transport is available. Marks stay off the
//! ledger; this is only the public market-data projection.

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

use bytes::Bytes;
use futures_util::StreamExt;
use matchengine_raft::order_book::Fixed;
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio::sync::watch;
use tracing::info;
use tracing::warn;

use crate::config::MarkSourceSpec;
use crate::feed::Registry;
use crate::feed::SymbolRuntime;
use crate::history::MarkObservation;
use crate::protocol;
use crate::protocol::MarkPriceView;

/// A quiet subject falls back to HTTP after this many poll intervals. Three
/// intervals tolerate one dropped publish without flapping the public view.
fn stale_after(spec: &MarkSourceSpec) -> Duration {
    Duration::from_millis(spec.poll_ms.max(250).saturating_mul(3))
}

/// Runs one mark source until shutdown.
///
/// NATS messages are published as they arrive. A ticker at `poll_ms` checks
/// freshness: a stale subject polls the HTTP fallback, and with no HTTP URL it
/// republishes the last observation as unhealthy so a terminal can show the
/// halt instead of silently freezing a healthy-looking mark.
pub async fn run(
    spec: MarkSourceSpec,
    runtime: Arc<SymbolRuntime>,
    registry: Arc<Mutex<Registry>>,
    nats_url: Option<String>,
    history: Option<mpsc::Sender<MarkObservation>>,
    mut stop: watch::Receiver<bool>,
) {
    let interval = Duration::from_millis(spec.poll_ms.max(100));
    let stale_after = stale_after(&spec);
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_millis(2_500))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            warn!(symbol = %spec.symbol, %error, "mark source client failed");
            return;
        }
    };
    let url = format!(
        "{}/v1/mark/{}",
        spec.url.trim_end_matches('/'),
        spec.instrument
    );
    let mut nats_rx = match (&nats_url, &spec.nats_subject) {
        (Some(nats_url), Some(subject)) => {
            let (tx, rx) = mpsc::channel(16);
            tokio::spawn(nats_loop(
                nats_url.clone(),
                subject.clone(),
                tx,
                stop.clone(),
            ));
            info!(
                symbol = %spec.symbol,
                %nats_url,
                %subject,
                "mark source subscribing over NATS"
            );
            Some(rx)
        }
        _ => None,
    };
    info!(symbol = %spec.symbol, %url, poll_ms = spec.poll_ms, "mark source polling");
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last: Option<MarkPriceView> = None;
    let mut last_nats: Option<Instant> = None;
    loop {
        if *stop.borrow() {
            break;
        }
        tokio::select! {
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() {
                    break;
                }
            }
            message = next_nats(&mut nats_rx) => {
                match message {
                    Some(payload) => match decode(&payload) {
                        Ok(view) => {
                            last_nats = Some(Instant::now());
                            let Some(view) = project_mark(view, last.as_ref()) else {
                                tracing::debug!(
                                    symbol = %spec.symbol,
                                    "unhealthy mark has no positive mark/index yet"
                                );
                                continue;
                            };
                            last = Some(view.clone());
                            publish(&runtime, &registry, &spec.symbol, view, history.as_ref());
                        }
                        Err(error) => warn!(symbol = %spec.symbol, %error, "bad mark NATS message"),
                    },
                    None => {
                        // The subscriber task only ends on shutdown or a
                        // closed channel; fall back to HTTP polling.
                        nats_rx = None;
                    }
                }
            }
            _ = ticker.tick() => {
                if last_nats.is_some_and(|at| at.elapsed() < stale_after) {
                    continue;
                }
                if !spec.url.is_empty() {
                    match fetch(&client, &url).await {
                        Ok(view) => {
                            let Some(view) = project_mark(view, last.as_ref()) else {
                                tracing::debug!(
                                    symbol = %spec.symbol,
                                    "unhealthy mark has no positive mark/index yet"
                                );
                                continue;
                            };
                            last = Some(view.clone());
                            publish(&runtime, &registry, &spec.symbol, view, history.as_ref());
                        }
                        Err(error) => {
                            let Some(mut stale) = last.clone() else {
                                warn!(symbol = %spec.symbol, %url, %error, "mark source unavailable");
                                continue;
                            };
                            stale.healthy = false;
                            stale.reason = error;
                            publish(&runtime, &registry, &spec.symbol, stale, history.as_ref());
                        }
                    }
                } else if let Some(mut stale) = last.clone() {
                    stale.healthy = false;
                    stale.reason = "mark source stale".to_string();
                    publish(&runtime, &registry, &spec.symbol, stale, history.as_ref());
                }
            }
        }
    }
}

/// Waits on the NATS receiver while it exists; never completes once it is
/// cleared so the ticker keeps running.
async fn next_nats(rx: &mut Option<mpsc::Receiver<Bytes>>) -> Option<Bytes> {
    match rx {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

fn decode(payload: &[u8]) -> Result<MarkPriceView, String> {
    let body: MarkResponse =
        serde_json::from_slice(payload).map_err(|error| format!("decode mark message: {error}"))?;
    parse_response(body)
}

/// Writes the latest observation into shared state and fans it out to every
/// `markPrice` subscriber. A healthy observation is also offered to the
/// durable mark-history writer; that queue is best-effort, so an unavailable
/// TDengine never stalls the public mark.
fn publish(
    runtime: &SymbolRuntime,
    registry: &Mutex<Registry>,
    symbol: &str,
    view: MarkPriceView,
    history: Option<&mpsc::Sender<MarkObservation>>,
) {
    {
        let mut shared = runtime.shared.lock().expect("state lock");
        shared.mark_price = Some(view.clone());
    }
    if view.healthy
        && view.timestamp_ms > 0
        && view.mark > Fixed::ZERO
        && view.index > Fixed::ZERO
        && let Some(history) = history
    {
        let _ = history.try_send(MarkObservation {
            symbol: symbol.to_string(),
            mark: view.mark,
            index: view.index,
            ts_ms: view.timestamp_ms,
        });
    }
    let payload = Bytes::from(protocol::mark_price_payload(&runtime.spec, &view));
    let mut registry = registry.lock().expect("registry lock");
    for key in [
        format!("{symbol}@markPrice"),
        format!("{symbol}@markPrice@1s"),
    ] {
        if registry.has_subscribers(&key) {
            let _ = registry.publish(&key, payload.clone());
        }
    }
}

/// Keeps one Core NATS subscription alive, reconnecting on failure. Core NATS
/// is at-most-once; the HTTP poll above is the durable fallback.
async fn nats_loop(
    url: String,
    subject: String,
    tx: mpsc::Sender<Bytes>,
    mut stop: watch::Receiver<bool>,
) {
    loop {
        if *stop.borrow() {
            return;
        }
        match tokio::time::timeout(Duration::from_secs(5), async_nats::connect(&url)).await {
            Ok(Ok(client)) => {
                info!(%url, %subject, "mark NATS subscriber connected");
                match client.subscribe(subject.clone()).await {
                    Ok(mut subscription) => loop {
                        tokio::select! {
                            changed = stop.changed() => {
                                if changed.is_err() || *stop.borrow() {
                                    return;
                                }
                            }
                            message = subscription.next() => match message {
                                Some(message) => {
                                    if tx.send(message.payload).await.is_err() {
                                        return;
                                    }
                                }
                                None => break,
                            }
                        }
                    },
                    Err(error) => warn!(%url, %subject, %error, "mark NATS subscribe failed"),
                }
            }
            Ok(Err(error)) => {
                warn!(%url, %error, "mark NATS connect failed; retrying");
            }
            Err(_) => warn!(%url, "mark NATS connect timed out; retrying"),
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() {
                    return;
                }
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MarkResponse {
    epoch: u64,
    mark: String,
    index: String,
    #[serde(default)]
    funding_rate: Option<String>,
    #[serde(default)]
    next_funding_ms: u64,
    #[serde(default)]
    open_interest: Option<String>,
    #[serde(default)]
    insurance_balance: Option<String>,
    #[serde(default)]
    funding_epoch: u64,
    timestamp_ms: u64,
    healthy: bool,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    sources: Vec<String>,
}

async fn fetch(client: &reqwest::Client, url: &str) -> Result<MarkPriceView, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| format!("mark request: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("mark service returned {}", response.status()));
    }
    let body = response
        .json::<MarkResponse>()
        .await
        .map_err(|error| format!("decode mark response: {error}"))?;
    parse_response(body)
}

/// Keeps the public mark/index positive while publishing an unhealthy source
/// view (deep source outage publishes zero mark/index): retain the previous
/// positive observation and expose `healthy=false` until a fresh mark arrives.
/// A first unhealthy observation with no positive fallback is not published.
fn project_mark(
    mut view: MarkPriceView,
    previous: Option<&MarkPriceView>,
) -> Option<MarkPriceView> {
    if !view.healthy
        && let Some(previous) =
            previous.filter(|prev| prev.mark > Fixed::ZERO && prev.index > Fixed::ZERO)
    {
        if view.mark <= Fixed::ZERO {
            view.mark = previous.mark;
        }
        if view.index <= Fixed::ZERO {
            view.index = previous.index;
        }
    }
    (view.mark > Fixed::ZERO && view.index > Fixed::ZERO).then_some(view)
}

fn parse_response(body: MarkResponse) -> Result<MarkPriceView, String> {
    let mark = body
        .mark
        .parse::<Fixed>()
        .map_err(|_| "invalid mark".to_string())?;
    let index = body
        .index
        .parse::<Fixed>()
        .map_err(|_| "invalid index".to_string())?;
    if mark < Fixed::ZERO
        || index < Fixed::ZERO
        || (body.healthy && (mark <= Fixed::ZERO || index <= Fixed::ZERO))
    {
        return Err("mark/index must be positive".to_string());
    }
    let funding_rate = body
        .funding_rate
        .as_deref()
        .map(str::parse::<Fixed>)
        .transpose()
        .map_err(|_| "invalid funding rate".to_string())?
        .unwrap_or(Fixed::ZERO);
    let open_interest = body
        .open_interest
        .as_deref()
        .map(str::parse::<Fixed>)
        .transpose()
        .map_err(|_| "invalid open interest".to_string())?
        .unwrap_or(Fixed::ZERO);
    let insurance_balance = body
        .insurance_balance
        .as_deref()
        .map(str::parse::<Fixed>)
        .transpose()
        .map_err(|_| "invalid insurance balance".to_string())?
        .unwrap_or(Fixed::ZERO);
    Ok(MarkPriceView {
        epoch: body.epoch,
        mark,
        index,
        funding_rate,
        next_funding_ms: body.next_funding_ms,
        open_interest,
        insurance_balance,
        funding_epoch: body.funding_epoch,
        timestamp_ms: body.timestamp_ms,
        healthy: body.healthy,
        reason: body.reason,
        sources: body.sources,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_mark_service_payload() {
        let body: MarkResponse = serde_json::from_value(serde_json::json!({
            "instrument": 1,
            "epoch": 42,
            "mark": "60001",
            "index": "60000",
            "price1": "60001",
            "price2": "60003",
            "price3": "60001",
            "basisEma": "0",
            "fundingRate": "0.0001",
            "nextFundingMs": 1796572800000u64,
            "openInterest": "12.5",
            "insuranceBalance": "1000",
            "fundingEpoch": 9,
            "timestampMs": 1796558273388u64,
            "healthy": true,
            "reason": "",
            "sources": ["binance", "okx", "bybit"]
        }))
        .unwrap();
        let view = parse_response(body).unwrap();
        assert_eq!(view.mark, "60001".parse::<Fixed>().unwrap());
        assert_eq!(view.index, "60000".parse::<Fixed>().unwrap());
        assert_eq!(view.funding_rate, "0.0001".parse::<Fixed>().unwrap());
        assert_eq!(view.next_funding_ms, 1_796_572_800_000);
        assert_eq!(view.open_interest, "12.5".parse::<Fixed>().unwrap());
        assert_eq!(view.insurance_balance, "1000".parse::<Fixed>().unwrap());
        assert_eq!(view.funding_epoch, 9);
        assert!(view.healthy);
        assert_eq!(view.sources.len(), 3);
    }

    #[test]
    fn decodes_the_nats_mark_view() {
        // `perp-mark` serializes the full `MarkView`; unknown fields are
        // ignored and the decimal strings parse exactly.
        let payload = serde_json::to_vec(&serde_json::json!({
            "instrument": 1,
            "epoch": 7,
            "mark": "61234.5",
            "index": "61230.25",
            "price1": "61234.5",
            "price2": "61236",
            "price3": "61234.5",
            "basisEma": "0",
            "fundingRate": "0.0001",
            "nextFundingMs": 1_796_572_800_000u64,
            "timestampMs": 1_796_558_273_388u64,
            "healthy": true,
            "reason": "",
            "sources": ["binance", "okx", "bybit"]
        }))
        .unwrap();
        let view = decode(&payload).unwrap();
        assert_eq!(view.mark, "61234.5".parse::<Fixed>().unwrap());
        assert_eq!(view.index, "61230.25".parse::<Fixed>().unwrap());
    }

    #[test]
    fn rejects_a_healthy_zero_mark() {
        let body: MarkResponse = serde_json::from_value(serde_json::json!({
            "epoch": 1, "mark": "0", "index": "60000", "timestampMs": 1,
            "healthy": true, "reason": ""
        }))
        .unwrap();
        assert!(parse_response(body).is_err());
    }

    #[test]
    fn unhealthy_zero_mark_keeps_the_last_positive_public_mark() {
        let previous = parse_response(
            serde_json::from_value::<MarkResponse>(serde_json::json!({
                "epoch": 1, "mark": "60000", "index": "60001", "timestampMs": 1,
                "healthy": true, "reason": ""
            }))
            .unwrap(),
        )
        .unwrap();
        let unhealthy = parse_response(
            serde_json::from_value::<MarkResponse>(serde_json::json!({
                "epoch": 2, "mark": "0", "index": "0", "timestampMs": 2,
                "healthy": false, "reason": "source quorum"
            }))
            .unwrap(),
        )
        .unwrap();
        let projected = project_mark(unhealthy, Some(&previous)).unwrap();
        assert_eq!(projected.mark, previous.mark);
        assert_eq!(projected.index, previous.index);
        assert!(!projected.healthy);
        assert_eq!(projected.reason, "source quorum");
        assert!(project_mark(projected, None).is_some());
    }

    #[test]
    fn an_unhealthy_first_mark_with_no_fallback_is_not_published() {
        let unhealthy = parse_response(
            serde_json::from_value::<MarkResponse>(serde_json::json!({
                "epoch": 1, "mark": "0", "index": "0", "timestampMs": 1,
                "healthy": false, "reason": "source quorum"
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(project_mark(unhealthy, None).is_none());
    }
}
