//! Options public mark/index projection.
//!
//! The off-ledger `options-pricer` publishes one `MarkView` per underlying over
//! NATS (primary) or HTTP (fallback). This task maps each mark entry to its
//! discovered contract symbol, merges the live BBO and publishes:
//!
//! - `<underlying>@optionMarkPrice`: one frame per contract per tick, latest
//!   value semantics (mark, IV, Greeks, stress margin, BBO, healthy flag).
//! - `!index@arr`: one array frame with the underlying index price.
//!
//! A quiet source republishes the last observation with `healthy:false` so a
//! terminal never freezes a healthy-looking mark. No ledger client is added.

use std::collections::BTreeMap;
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

use crate::config::OptionMarkSpec;
use crate::feed::Registry;
use crate::feed::SymbolMap;
use crate::protocol;
use crate::protocol::OptionMarkRecord;

fn stale_after(spec: &OptionMarkSpec) -> Duration {
    Duration::from_millis(spec.poll_ms.max(250).saturating_mul(3))
}

/// Runs one options mark source until shutdown.
pub async fn run(
    spec: OptionMarkSpec,
    symbols: SymbolMap,
    registry: Arc<Mutex<Registry>>,
    nats_url: Option<String>,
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
            warn!(underlying = %spec.underlying, %error, "options mark client failed");
            return;
        }
    };
    let http_url = format!(
        "{}/v1/mark/{}",
        spec.url.trim_end_matches('/'),
        spec.underlying_id
    );
    let mut nats_rx = match (&nats_url, &spec.nats_subject) {
        (Some(nats_url), Some(subject)) => {
            let (tx, rx) = mpsc::channel(8);
            tokio::spawn(nats_loop(
                nats_url.clone(),
                subject.clone(),
                tx,
                stop.clone(),
            ));
            info!(
                underlying = %spec.underlying,
                %nats_url,
                %subject,
                "options mark source subscribing over NATS"
            );
            Some(rx)
        }
        _ => None,
    };
    if !spec.url.is_empty() {
        info!(underlying = %spec.underlying, %http_url, poll_ms = spec.poll_ms, "options mark HTTP fallback");
    }
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    if !spec.oi_url.is_empty() {
        tokio::spawn(open_interest_loop(
            spec.oi_url.clone(),
            spec.underlying.clone(),
            registry.clone(),
            stop.clone(),
        ));
    }
    let mut last: Option<MarkView> = None;
    let mut last_seen: Option<Instant> = None;
    let mut publish_state = PublishState::default();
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
                            last_seen = Some(Instant::now());
                            publish(&spec, &view, &symbols, &registry, &mut publish_state);
                            last = Some(view);
                        }
                        Err(error) => warn!(underlying = %spec.underlying, %error, "bad options mark NATS message"),
                    },
                    None => nats_rx = None,
                }
            }
            _ = ticker.tick() => {
                let quiet = last_seen.is_none_or(|seen| seen.elapsed() >= stale_after);
                if quiet && !spec.url.is_empty() {
                    match fetch(&client, &http_url).await {
                        Ok(view) => {
                            last_seen = Some(Instant::now());
                            publish(&spec, &view, &symbols, &registry, &mut publish_state);
                            last = Some(view);
                        }
                        Err(error) => {
                            if let Some(view) = last.as_mut() {
                                view.healthy = false;
                                view.source_error = Some(error);
                                publish(&spec, view, &symbols, &registry, &mut publish_state);
                            }
                        }
                    }
                } else if quiet
                    && let Some(view) = last.as_mut()
                {
                    // No HTTP fallback: keep the last observation visible but
                    // mark it unhealthy instead of freezing a healthy-looking
                    // mark.
                    view.healthy = false;
                    view.source_error = Some("stale_mark".to_string());
                    publish(&spec, view, &symbols, &registry, &mut publish_state);
                }
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenInterestRow {
    symbol: String,
    sum_open_interest: Fixed,
    #[serde(default)]
    sum_open_interest_usd: Fixed,
    #[serde(default)]
    timestamp: Option<serde_json::Value>,
}

async fn fetch_open_interest(
    client: &reqwest::Client,
    url: &str,
) -> Result<Vec<OpenInterestRow>, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| format!("open-interest request: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "open-interest endpoint returned {}",
            response.status()
        ));
    }
    response
        .json::<Vec<OpenInterestRow>>()
        .await
        .map_err(|error| format!("decode open interest: {error}"))
}

async fn open_interest_loop(
    url: String,
    underlying: String,
    registry: Arc<Mutex<Registry>>,
    mut stop: watch::Receiver<bool>,
) {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            warn!(%underlying, %error, "open-interest client failed");
            return;
        }
    };
    let mut ticker = tokio::time::interval(Duration::from_secs(60));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() {
                    return;
                }
            }
            _ = ticker.tick() => {
                match fetch_open_interest(&client, &url).await {
                    Ok(rows) => publish_open_interest(&underlying, &registry, rows),
                    Err(error) => warn!(%underlying, %error, "options open-interest poll failed"),
                }
            }
        }
    }
}

fn publish_open_interest(
    underlying: &str,
    registry: &Arc<Mutex<Registry>>,
    rows: Vec<OpenInterestRow>,
) {
    let mut grouped: std::collections::BTreeMap<String, Vec<Bytes>> =
        std::collections::BTreeMap::new();
    for row in rows {
        let Some(expiration) = row.symbol.split('-').nth(1) else {
            continue;
        };
        let ts = row
            .timestamp
            .as_ref()
            .and_then(|value| {
                value
                    .as_u64()
                    .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
            })
            .unwrap_or_else(now_ms);
        let key = format!("{underlying}@optionOpenInterest@{expiration}");
        grouped.entry(key).or_default().push(
            protocol::option_open_interest_payload(
                &row.symbol,
                expiration,
                row.sum_open_interest,
                row.sum_open_interest_usd,
                ts,
            )
            .into(),
        );
    }
    let prefix = format!("{underlying}@optionOpenInterest@");
    let mut registry = registry.lock().expect("registry lock");
    registry.retain_latest_frames_prefix(&prefix, |key| grouped.contains_key(key));
    for (key, payloads) in grouped {
        registry.publish_latest_frames(&key, payloads);
    }
}

async fn next_nats(receiver: &mut Option<mpsc::Receiver<Bytes>>) -> Option<Bytes> {
    match receiver {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

async fn fetch(client: &reqwest::Client, url: &str) -> Result<MarkView, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| format!("options mark request: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("options pricer returned {}", response.status()));
    }
    let body = response
        .text()
        .await
        .map_err(|error| format!("options mark body: {error}"))?;
    decode(body.as_bytes())
}

fn decode(bytes: &[u8]) -> Result<MarkView, String> {
    let view: MarkView =
        serde_json::from_slice(bytes).map_err(|error| format!("decode options mark: {error}"))?;
    if view.underlying_price <= Fixed::ZERO {
        return Err("options underlying price must be positive".to_string());
    }
    Ok(view)
}

/// Last published signatures per stream so unchanged pricer ticks are not
/// fanned out to subscribers. Volatile metadata (`E`, checkpoint `epoch`) is
/// excluded: downstream clients only need a frame when the mark data changes.
#[derive(Default)]
struct PublishState {
    singular_signatures: BTreeMap<u32, String>,
    batch_signature: Option<String>,
    index_signature: Option<String>,
}

fn payload_signature(payload: &[u8]) -> String {
    let mut value: serde_json::Value =
        serde_json::from_slice(payload).unwrap_or(serde_json::Value::Null);
    strip_volatile_metadata(&mut value);
    value.to_string()
}

fn strip_volatile_metadata(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            map.remove("E");
            map.remove("epoch");
            for entry in map.values_mut() {
                strip_volatile_metadata(entry);
            }
        }
        serde_json::Value::Array(items) => {
            for entry in items {
                strip_volatile_metadata(entry);
            }
        }
        _ => {}
    }
}

fn publish(
    spec: &OptionMarkSpec,
    view: &MarkView,
    symbols: &SymbolMap,
    registry: &Arc<Mutex<Registry>>,
    state: &mut PublishState,
) {
    let mut records: Vec<(
        OptionMarkRecord,
        Option<matchengine_raft::market_data::BboRecord>,
    )> = Vec::with_capacity(view.marks.len());
    let map = symbols.read().expect("symbol map lock");
    for entry in &view.marks {
        let Some(symbol) = entry
            .symbol
            .as_deref()
            .map(str::to_ascii_lowercase)
            .filter(|symbol| !symbol.is_empty())
        else {
            // A pricer without public symbols cannot be routed safely.
            continue;
        };
        // Publish even when the discovery runtime has not caught up. The
        // pricer's mark view already carries the feed symbol; the runtime only
        // contributes the display name and the optional BBO.
        let runtime = map.get(&symbol);
        let (bbo, last, volume) =
            runtime
                .as_ref()
                .map_or((None, Fixed::ZERO, Fixed::ZERO), |runtime| {
                    let state = runtime.shared.lock().expect("symbol state lock");
                    (state.bbo.clone(), state.rolling.last, state.rolling.volume)
                });
        // Side IVs belong to the live orderbook side. The pricer's side IVs
        // come from its quote feed; expose them only when the engine BBO
        // actually has that side, otherwise a stale/synthetic quote shows an
        // ask/bid IV next to an empty orderbook.
        let has_bid = bbo.as_ref().is_some_and(|bbo| bbo.bid > Fixed::ZERO);
        let has_ask = bbo.as_ref().is_some_and(|bbo| bbo.ask > Fixed::ZERO);
        let record = OptionMarkRecord {
            contract: entry.contract,
            symbol: runtime.map_or_else(|| symbol.clone(), |runtime| runtime.spec.symbol.clone()),
            mark: entry.mark,
            iv: entry.iv,
            bid_iv: if has_bid { entry.bid_iv } else { None },
            ask_iv: if has_ask { entry.ask_iv } else { None },
            delta: entry.delta,
            gamma: entry.gamma,
            vega: entry.vega,
            theta: entry.theta,
            rho: entry.rho,
            stress_im_per_contract: entry.stress_im_per_contract,
            stress_mm_per_contract: entry.stress_mm_per_contract,
            last,
            volume,
        };
        records.push((record, bbo));
    }
    drop(map);
    let reason = view.source_error.as_deref().unwrap_or("");
    let mark_key = format!("{}@optionMarkPrice", spec.underlying);
    let batch_key = format!("{}@optionMarkPrice@batch", spec.underlying);
    let mut registry = registry.lock().expect("registry lock");
    // The legacy per-contract fan-out is built only when a client actually
    // subscribes to it; batch subscribers receive one frame per change.
    if registry.has_subscribers(&mark_key) {
        let mut latest = BTreeMap::new();
        for (record, bbo) in &records {
            let payload = protocol::option_mark_payload(
                &spec.underlying_code,
                view.underlying_price,
                record,
                bbo.as_ref(),
                view.epoch,
                view.ts_ms,
                view.healthy,
                reason,
            );
            let signature = payload_signature(&payload);
            if state.singular_signatures.get(&record.contract) != Some(&signature) {
                registry.publish(&mark_key, payload.clone().into());
                state.singular_signatures.insert(record.contract, signature);
            }
            latest.insert(record.contract, bytes::Bytes::from(payload));
        }
        state
            .singular_signatures
            .retain(|contract, _| latest.contains_key(contract));
        registry.cache_latest_frames(&mark_key, latest.into_values().collect());
    }
    let batch = protocol::option_mark_batch_payload(
        &spec.underlying_code,
        view.underlying_price,
        &records,
        view.epoch,
        view.ts_ms,
        view.healthy,
        reason,
    );
    let batch_signature = payload_signature(&batch);
    if state.batch_signature.as_deref() != Some(&batch_signature) {
        registry.publish_latest_frames(&batch_key, vec![bytes::Bytes::from(batch)]);
        state.batch_signature = Some(batch_signature);
    }
    let index =
        protocol::option_index_payload(&spec.underlying_code, view.underlying_price, view.ts_ms);
    let index_signature = payload_signature(&index);
    if state.index_signature.as_deref() != Some(&index_signature) {
        registry.publish_latest_frames("!index@arr", vec![bytes::Bytes::from(index)]);
        state.index_signature = Some(index_signature);
    }
}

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
                info!(%url, %subject, "options mark NATS connected");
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
                    Err(error) => {
                        warn!(%url, %subject, %error, "options mark NATS subscribe failed")
                    }
                }
            }
            Ok(Err(error)) => warn!(%url, %error, "options mark NATS connect failed; retrying"),
            Err(_) => warn!(%url, "options mark NATS connect timed out; retrying"),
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

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MarkView {
    underlying_price: Fixed,
    epoch: u64,
    ts_ms: u64,
    #[serde(default)]
    healthy: bool,
    #[serde(default)]
    source_error: Option<String>,
    #[serde(default)]
    marks: Vec<MarkEntry>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MarkEntry {
    contract: u32,
    #[serde(default)]
    symbol: Option<String>,
    mark: Fixed,
    iv: Fixed,
    #[serde(default)]
    bid_iv: Option<Fixed>,
    #[serde(default)]
    ask_iv: Option<Fixed>,
    #[serde(default)]
    delta: Fixed,
    #[serde(default)]
    gamma: Fixed,
    #[serde(default)]
    vega: Fixed,
    #[serde(default)]
    theta: Fixed,
    #[serde(default)]
    rho: Fixed,
    #[serde(default)]
    stress_im_per_contract: Fixed,
    #[serde(default)]
    stress_mm_per_contract: Fixed,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |value| value.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::RwLock;

    fn entry(symbol: &str) -> MarkEntry {
        entry_with_contract(symbol, 11)
    }

    fn entry_with_contract(symbol: &str, contract: u32) -> MarkEntry {
        MarkEntry {
            contract,
            symbol: Some(symbol.to_string()),
            mark: Fixed::from_units(12),
            iv: Fixed::from_units(1) / Fixed::from_units(4),
            bid_iv: Some(Fixed::from_units(1) / Fixed::from_units(5)),
            ask_iv: Some(Fixed::from_units(3) / Fixed::from_units(10)),
            delta: Fixed::from_units(1) / Fixed::from_units(2),
            gamma: Fixed::from_units(1) / Fixed::from_units(100),
            vega: Fixed::from_units(1) / Fixed::from_units(10),
            theta: -Fixed::from_units(1) / Fixed::from_units(20),
            rho: Fixed::from_units(1) / Fixed::from_units(50),
            stress_im_per_contract: Fixed::from_units(4_000),
            stress_mm_per_contract: Fixed::from_units(3_000),
        }
    }

    #[test]
    fn decodes_the_pricer_mark_view() {
        let payload = serde_json::to_vec(&serde_json::json!({
            "schema": 1,
            "underlying": 7,
            "underlyingPrice": "630.12",
            "underlyingTsMs": 1_796_991_000_000u64,
            "epoch": 42,
            "tsMs": 1_796_991_000_500u64,
            "healthy": true,
            "marks": [{
                "contract": 11,
                "symbol": "QQQ-261225-650-C",
                "mark": "12",
                "iv": "0.25",
                "delta": "0.5",
                "gamma": "0.01",
                "vega": "0.1",
                "theta": "-0.05",
                "rho": "0.02",
                "stressImPerContract": "4000",
                "stressMmPerContract": "3000"
            }]
        }))
        .unwrap();
        let view = decode(&payload).unwrap();
        assert_eq!("630.12".parse::<Fixed>().unwrap(), view.underlying_price);
        assert_eq!(1, view.marks.len());
        assert_eq!(Some("QQQ-261225-650-C"), view.marks[0].symbol.as_deref());
        assert_eq!("0.25".parse::<Fixed>().unwrap(), view.marks[0].iv);
    }

    #[test]
    fn rejects_a_zero_underlying_price() {
        let payload = br#"{"underlying":7,"underlyingPrice":"0","epoch":1,"tsMs":1,"marks":[]}"#;
        assert!(decode(payload).is_err());
    }

    #[test]
    fn publishes_open_interest_rows() {
        let registry = Arc::new(Mutex::new(Registry::default()));
        let mut receiver = registry
            .lock()
            .unwrap()
            .try_subscribe("qqq@optionOpenInterest@261211", 8, 8)
            .unwrap();
        publish_open_interest(
            "qqq",
            &registry,
            vec![OpenInterestRow {
                symbol: "QQQ-261211-630-C".to_string(),
                sum_open_interest: Fixed::from_units(12),
                sum_open_interest_usd: Fixed::from_units(7_560),
                timestamp: Some(serde_json::json!(1_000)),
            }],
        );
        let payload = receiver.try_recv().expect("open interest frame");
        let value: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!("optionOpenInterest", value["e"]);
        assert_eq!("QQQ-261211-630-C", value["s"]);
        assert_eq!("261211", value["expiration"]);
        assert_eq!("12", value["sumOpenInterest"]);
        assert_eq!("7560", value["sumOpenInterestUsd"]);
        let cached = registry
            .lock()
            .unwrap()
            .cached_latest_frames("qqq@optionOpenInterest@261211");
        assert_eq!(1, cached.len());
        assert_eq!(payload, cached[0]);

        // A later expiry replaces the cached open-interest group; the old
        // chain's latest-value replay payload is released.
        publish_open_interest(
            "qqq",
            &registry,
            vec![OpenInterestRow {
                symbol: "QQQ-261218-630-C".to_string(),
                sum_open_interest: Fixed::from_units(9),
                sum_open_interest_usd: Fixed::from_units(4_000),
                timestamp: Some(serde_json::json!(2_000)),
            }],
        );
        let registry = registry.lock().unwrap();
        assert!(
            registry
                .cached_latest_frames("qqq@optionOpenInterest@261211")
                .is_empty()
        );
        assert_eq!(
            1,
            registry
                .cached_latest_frames("qqq@optionOpenInterest@261218")
                .len()
        );
    }

    #[test]
    fn publishes_one_batch_mark_frame_and_caches_it() {
        let registry = Arc::new(Mutex::new(Registry::default()));
        let mut individual = registry
            .lock()
            .unwrap()
            .try_subscribe("qqq@optionMarkPrice", 8, 8)
            .unwrap();
        let mut batch = registry
            .lock()
            .unwrap()
            .try_subscribe("qqq@optionMarkPrice@batch", 8, 8)
            .unwrap();
        let spec = OptionMarkSpec {
            underlying: "qqq".to_string(),
            underlying_code: "QQQ".to_string(),
            underlying_id: 7,
            url: String::new(),
            nats_subject: None,
            oi_url: String::new(),
            poll_ms: 1000,
        };
        let view = MarkView {
            underlying_price: Fixed::from_units(630),
            epoch: 9,
            ts_ms: 2_000,
            healthy: true,
            source_error: None,
            marks: vec![
                entry_with_contract("qqq-261214-645-c", 11),
                entry_with_contract("qqq-261214-650-c", 12),
            ],
        };
        let symbols: SymbolMap = Arc::new(RwLock::new(HashMap::new()));
        let mut state = PublishState::default();
        publish(&spec, &view, &symbols, &registry, &mut state);
        // Singular compatibility fan-out still emits one frame per contract.
        assert!(individual.try_recv().is_ok());
        assert!(individual.try_recv().is_ok());
        // Batch subscribers get exactly one frame carrying every contract.
        let payload = batch.try_recv().expect("batch mark frame");
        let value: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!("optionMarkPriceBatch", value["e"]);
        assert_eq!("QQQ", value["u"]);
        assert_eq!("630", value["i"]);
        assert_eq!(9, value["epoch"]);
        assert_eq!(true, value["h"]);
        let marks = value["marks"].as_array().expect("batch marks");
        assert_eq!(2, marks.len());
        assert_eq!("qqq-261214-645-c", marks[0]["s"]);
        assert_eq!("12", marks[0]["mp"]);
        assert_eq!("0", marks[0]["bo"]);
        let cached = registry
            .lock()
            .unwrap()
            .cached_latest_frames("qqq@optionMarkPrice@batch");
        assert_eq!(1, cached.len());
        assert_eq!(
            2,
            registry
                .lock()
                .unwrap()
                .cached_latest_frames("qqq@optionMarkPrice")
                .len()
        );
    }

    #[test]
    fn skips_unchanged_option_mark_frames() {
        let registry = Arc::new(Mutex::new(Registry::default()));
        let mut individual = registry
            .lock()
            .unwrap()
            .try_subscribe("qqq@optionMarkPrice", 8, 8)
            .unwrap();
        let mut batch = registry
            .lock()
            .unwrap()
            .try_subscribe("qqq@optionMarkPrice@batch", 8, 8)
            .unwrap();
        let mut index = registry
            .lock()
            .unwrap()
            .try_subscribe("!index@arr", 8, 8)
            .unwrap();
        let spec = OptionMarkSpec {
            underlying: "qqq".to_string(),
            underlying_code: "QQQ".to_string(),
            underlying_id: 7,
            url: String::new(),
            nats_subject: None,
            oi_url: String::new(),
            poll_ms: 1000,
        };
        let symbols: SymbolMap = Arc::new(RwLock::new(HashMap::new()));
        let mut state = PublishState::default();
        let mut view = MarkView {
            underlying_price: Fixed::from_units(630),
            epoch: 1,
            ts_ms: 1_000,
            healthy: true,
            source_error: None,
            marks: vec![
                entry_with_contract("qqq-261214-645-c", 11),
                entry_with_contract("qqq-261214-650-c", 12),
            ],
        };
        publish(&spec, &view, &symbols, &registry, &mut state);
        while individual.try_recv().is_ok() {}
        let first_batch = batch.try_recv().expect("first batch");
        assert!(index.try_recv().is_ok());

        // A new timestamp/checkpoint epoch with identical mark data must not
        // fan out another frame.
        view.ts_ms = 2_000;
        view.epoch = 2;
        publish(&spec, &view, &symbols, &registry, &mut state);
        assert!(individual.try_recv().is_err());
        assert!(batch.try_recv().is_err());
        assert!(index.try_recv().is_err());
        assert_eq!(
            first_batch,
            registry
                .lock()
                .unwrap()
                .cached_latest_frames("qqq@optionMarkPrice@batch")[0]
        );

        // Only the changed contract and the aggregate streams are published.
        view.marks[1].mark = Fixed::from_units(13);
        view.ts_ms = 3_000;
        publish(&spec, &view, &symbols, &registry, &mut state);
        let single = individual.try_recv().expect("changed contract");
        let single: serde_json::Value = serde_json::from_slice(&single).unwrap();
        assert_eq!("qqq-261214-650-c", single["s"]);
        assert!(individual.try_recv().is_err());
        let changed_batch = batch.try_recv().expect("changed batch");
        let changed_batch: serde_json::Value = serde_json::from_slice(&changed_batch).unwrap();
        assert_eq!(3_000, changed_batch["E"]);
        assert_eq!("13", changed_batch["marks"][1]["mp"]);
        assert!(index.try_recv().is_err());

        // Health transitions are changes even when prices are unchanged.
        view.healthy = false;
        view.source_error = Some("stale_mark".to_string());
        view.ts_ms = 4_000;
        publish(&spec, &view, &symbols, &registry, &mut state);
        let degraded = batch.try_recv().expect("degraded batch");
        let degraded: serde_json::Value = serde_json::from_slice(&degraded).unwrap();
        assert_eq!(false, degraded["h"]);
        assert_eq!("stale_mark", degraded["reason"]);
    }

    #[test]
    fn publishes_a_mark_before_discovery_has_a_runtime() {
        let registry = Arc::new(Mutex::new(Registry::default()));
        let mut receiver = registry
            .lock()
            .unwrap()
            .try_subscribe("qqq@optionMarkPrice", 8, 8)
            .unwrap();
        let spec = OptionMarkSpec {
            underlying: "qqq".to_string(),
            underlying_code: "QQQ".to_string(),
            underlying_id: 7,
            url: String::new(),
            nats_subject: None,
            oi_url: String::new(),
            poll_ms: 1000,
        };
        let view = MarkView {
            underlying_price: Fixed::from_units(630),
            epoch: 1,
            ts_ms: 2,
            healthy: true,
            source_error: None,
            marks: vec![entry("qqq-261214-645-c")],
        };
        let symbols: SymbolMap = Arc::new(RwLock::new(HashMap::new()));
        let mut state = PublishState::default();
        publish(&spec, &view, &symbols, &registry, &mut state);
        let payload = receiver.try_recv().expect("mark frame");
        let value: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!("qqq-261214-645-c", value["s"]);
        assert_eq!(11, value["contract"]);
        assert_eq!("0", value["bo"]);
        assert_eq!("0", value["ao"]);
        assert!(value["bidIv"].is_null());
        assert!(value["askIv"].is_null());
    }

    #[test]
    fn mark_payload_merges_the_bbo_and_actual_fields() {
        let record = OptionMarkRecord {
            contract: 11,
            symbol: "qqq-261225-650-c".to_string(),
            mark: Fixed::from_units(12),
            iv: Fixed::from_units(1) / Fixed::from_units(4),
            bid_iv: None,
            ask_iv: None,
            delta: Fixed::ZERO,
            gamma: Fixed::ZERO,
            vega: Fixed::ZERO,
            theta: Fixed::ZERO,
            rho: Fixed::ZERO,
            stress_im_per_contract: Fixed::from_units(4_000),
            stress_mm_per_contract: Fixed::from_units(3_000),
            last: Fixed::from_units(12),
            volume: Fixed::from_units(5),
        };
        let bbo = matchengine_raft::market_data::BboRecord {
            last_trade: None,
            bid: Fixed::from_units(11),
            bid_volume: Fixed::from_units(2),
            ask: Fixed::from_units(13),
            ask_volume: Fixed::from_units(3),
            mid: None,
            spread: None,
        };
        let value: serde_json::Value = serde_json::from_slice(&protocol::option_mark_payload(
            "QQQ",
            Fixed::from_units(630),
            &record,
            Some(&bbo),
            42,
            1_000,
            true,
            "",
        ))
        .unwrap();
        assert_eq!("optionMarkPrice", value["e"]);
        assert_eq!("qqq-261225-650-c", value["s"]);
        assert_eq!("12", value["mp"]);
        assert_eq!("12", value["last"]);
        assert_eq!("5", value["volume"]);
        assert_eq!("11", value["bo"]);
        assert_eq!("13", value["ao"]);
        assert_eq!("2", value["bq"]);
        assert_eq!("3", value["aq"]);
        assert_eq!(true, value["h"]);
        let entry = entry("qqq-261225-650-c");
        assert_eq!(11, entry.contract);
    }
}
