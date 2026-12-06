//! Public perpetual index/mark stream.
//!
//! `perp-mark` publishes the private risk observation over HTTP. This task
//! polls it, keeps the latest `MarkPriceView` for subscribe-time snapshots and
//! fans a Binance-style `markPriceUpdate` out to `<symbol>@markPrice` and
//! `<symbol>@markPrice@1s` subscribers. Marks stay off the ledger; this is only
//! the public market-data projection.

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use bytes::Bytes;
use matchengine_raft::order_book::Fixed;
use serde::Deserialize;
use tokio::sync::watch;
use tracing::info;
use tracing::warn;

use crate::config::MarkSourceSpec;
use crate::feed::Registry;
use crate::feed::SymbolRuntime;
use crate::protocol;
use crate::protocol::MarkPriceView;

/// Polls one mark source until shutdown. Transport errors keep the last
/// observation but publish it as unhealthy, so a terminal can show the halt
/// instead of silently freezing a healthy-looking mark.
pub async fn run(
    spec: MarkSourceSpec,
    runtime: Arc<SymbolRuntime>,
    registry: Arc<Mutex<Registry>>,
    mut stop: watch::Receiver<bool>,
) {
    let interval = Duration::from_millis(spec.poll_ms.max(100));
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
    info!(symbol = %spec.symbol, %url, poll_ms = spec.poll_ms, "mark source polling");
    let mut last: Option<MarkPriceView> = None;
    loop {
        if *stop.borrow() {
            break;
        }
        let view = match fetch(&client, &url).await {
            Ok(view) => {
                last = Some(view.clone());
                view
            }
            Err(error) => {
                let Some(mut stale) = last.clone() else {
                    warn!(symbol = %spec.symbol, %url, %error, "mark source unavailable");
                    if wait(&mut stop, interval).await {
                        break;
                    }
                    continue;
                };
                stale.healthy = false;
                stale.reason = error;
                stale
            }
        };
        {
            let mut shared = runtime.shared.lock().expect("state lock");
            shared.mark_price = Some(view.clone());
        }
        let payload = Bytes::from(protocol::mark_price_payload(&runtime.spec, &view));
        {
            let mut registry = registry.lock().expect("registry lock");
            for key in [
                format!("{}@markPrice", spec.symbol),
                format!("{}@markPrice@1s", spec.symbol),
            ] {
                if registry.has_subscribers(&key) {
                    let _ = registry.publish(&key, payload.clone());
                }
            }
        }
        if wait(&mut stop, interval).await {
            break;
        }
    }
}

async fn wait(stop: &mut watch::Receiver<bool>, interval: Duration) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(interval) => false,
        changed = stop.changed() => changed.is_err() || *stop.borrow(),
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

fn parse_response(body: MarkResponse) -> Result<MarkPriceView, String> {
    let mark = body
        .mark
        .parse::<Fixed>()
        .map_err(|_| "invalid mark".to_string())?;
    let index = body
        .index
        .parse::<Fixed>()
        .map_err(|_| "invalid index".to_string())?;
    if mark <= Fixed::ZERO || index <= Fixed::ZERO {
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
    fn rejects_a_zero_mark() {
        let body: MarkResponse = serde_json::from_value(serde_json::json!({
            "epoch": 1, "mark": "0", "index": "60000", "timestampMs": 1,
            "healthy": false, "reason": "bad"
        }))
        .unwrap();
        assert!(parse_response(body).is_err());
    }
}
