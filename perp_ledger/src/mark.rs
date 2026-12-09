//! Index/mark aggregation for perpetual markets (#46c).
//!
//! The mark is an off-ledger observation. This module owns only the
//! deterministic aggregation and exchange-payload parsing; the `perp-mark`
//! binary publishes it, writes coarse checkpoints and triggers mark-based
//! conditionals. Normal placements and fills never carry a mark.
//!
//! The formula follows the Binance/OKX/Bybit core three-reference median:
//!
//! ```text
//! P1 = index + EMA(mid - index)                  (smoothed basis)
//! P2 = index * (1 + funding_rate * time_to_funding / interval)
//! P3 = median(best_bid, best_ask, last)
//! mark = median(P1, P2, P3)
//! ```
//!
//! A single manipulated venue cannot move the mark: the index is a trimmed
//! median with an outlier filter, and the mark is a median of the three
//! references. Staleness/source quorum/divergence make the view unhealthy;
//! consumers must refuse risk-increasing orders and triggers in that state.

use std::collections::HashMap;

use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::fixed::SCALE;

use crate::client::ClientError;
use crate::client::PerpLedgerClient;
use crate::submit::MAX_BATCH_COMMANDS;
use crate::types::PerpCommand;
use crate::types::PerpOutcome;
use crate::types::TriggerKind;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;

/// Basis points denominator.
pub const BPS: i128 = 10_000;

/// Source freshness and aggregation policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkConfig {
    /// Minimum independent sources needed for a healthy index.
    pub min_sources: usize,
    /// Reject a source whose index deviates from the raw median by more than
    /// this many basis points.
    pub max_source_deviation_bps: u32,
    /// Mark-vs-index divergence that makes the view unhealthy. The mark is not
    /// clamped; the consumer refuses new risk instead.
    pub max_mark_deviation_bps: u32,
    /// Instrument funding interval, used for the funding-time reference.
    pub funding_interval_ms: u64,
    /// EMA alpha for the basis (0.2 = 20% of the current basis).
    pub basis_alpha: Fixed,
    /// A source older than this fails freshness.
    pub max_age_ms: u64,
}

impl MarkConfig {
    pub fn from_instrument(spec: &crate::types::InstrumentSpec, min_sources: usize) -> Self {
        Self {
            min_sources: min_sources.max(1),
            max_source_deviation_bps: spec.max_mark_deviation_bps.max(1),
            max_mark_deviation_bps: spec.max_mark_deviation_bps.max(1),
            funding_interval_ms: spec.funding_interval_ms.max(1),
            basis_alpha: Fixed::from_raw(SCALE / 5),
            max_age_ms: spec.max_mark_age_ms.max(1),
        }
    }
}

/// HTTP client for the `perp-mark` publisher. Funding and liquidation workers
/// read the live view from here; the ledger only receives decisions and coarse
/// checkpoints.
pub struct MarkHttpClient {
    base: String,
    http: reqwest::Client,
}

impl MarkHttpClient {
    pub fn new(addr: &str) -> Result<Self, String> {
        let base = if addr.starts_with("http://") || addr.starts_with("https://") {
            addr.trim_end_matches('/').to_string()
        } else {
            format!("http://{}", addr.trim_end_matches('/'))
        };
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(1_500))
            .build()
            .map_err(|error| format!("mark client: {error}"))?;
        Ok(Self { base, http })
    }

    pub async fn view(&self, instrument: u32) -> Result<Option<MarkView>, String> {
        let response = self
            .http
            .get(format!("{}/v1/mark/{instrument}", self.base))
            .send()
            .await
            .map_err(|error| format!("mark service: {error}"))?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(format!("mark service returned {}", response.status()));
        }
        response
            .json::<MarkView>()
            .await
            .map(Some)
            .map_err(|error| format!("decode mark service response: {error}"))
    }
}

/// One normalized venue observation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VenueQuote {
    pub venue: String,
    pub index: Fixed,
    pub bid: Fixed,
    pub ask: Fixed,
    pub last: Fixed,
    #[serde(default)]
    pub funding_rate: Fixed,
    #[serde(default)]
    pub next_funding_ms: u64,
    pub timestamp_ms: u64,
}

/// A file/mock source document. `quotes` may also be a bare array.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuoteDocument {
    #[serde(default)]
    pub quotes: Vec<VenueQuote>,
}

/// The published mark observation. This is a risk input, never a ledger tick.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkView {
    pub instrument: u32,
    /// Monotonic observation epoch (also used as the checkpoint epoch).
    pub epoch: u64,
    pub mark: Fixed,
    pub index: Fixed,
    pub price_1: Fixed,
    pub price_2: Fixed,
    pub price_3: Fixed,
    pub basis_ema: Fixed,
    pub funding_rate: Fixed,
    /// Next funding boundary from the venue payload (0 when unknown).
    #[serde(default)]
    pub next_funding_ms: u64,
    /// Replicated open interest observed alongside the mark (base units).
    #[serde(default)]
    pub open_interest: Fixed,
    /// Insurance-pool balance observed alongside the mark.
    #[serde(default)]
    pub insurance_balance: Fixed,
    /// Replicated funding epoch observed alongside the mark.
    #[serde(default)]
    pub funding_epoch: u64,
    pub timestamp_ms: u64,
    pub healthy: bool,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub sources: Vec<String>,
}

impl MarkView {
    /// A simple healthy view for tests and deterministic trigger loops.
    pub fn from_mark(instrument: u32, epoch: u64, mark: Fixed, timestamp_ms: u64) -> Self {
        Self {
            instrument,
            epoch,
            mark,
            index: mark,
            price_1: mark,
            price_2: mark,
            price_3: mark,
            basis_ema: Fixed::ZERO,
            funding_rate: Fixed::ZERO,
            next_funding_ms: 0,
            open_interest: Fixed::ZERO,
            insurance_balance: Fixed::ZERO,
            funding_epoch: 0,
            timestamp_ms,
            healthy: true,
            reason: String::new(),
            sources: Vec::new(),
        }
    }

    /// The coarse checkpoint form accepted by `SetMarkCheckpoint`.
    pub fn checkpoint(&self) -> crate::types::MarkPoint {
        crate::types::MarkPoint {
            index: self.index,
            mark: self.mark,
            timestamp_ms: self.timestamp_ms,
        }
    }

    /// Detect a stale view for a consumer at `now_ms`.
    pub fn fresh_at(&self, now_ms: u64, max_age_ms: u64) -> bool {
        self.healthy && now_ms.saturating_sub(self.timestamp_ms) <= max_age_ms
    }
}

/// Per-instrument mark state (basis EMA and epoch).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MarkEngine {
    basis_ema: Option<Fixed>,
    epoch: u64,
}

impl MarkEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Aggregate the given observations at `now_ms`. The epoch is monotonic
    /// even when two observations share a wall-clock millisecond.
    pub fn observe(
        &mut self,
        instrument: u32,
        quotes: &[VenueQuote],
        config: &MarkConfig,
        now_ms: u64,
    ) -> MarkView {
        self.epoch = self.epoch.saturating_add(1).max(now_ms.max(1));
        let epoch = self.epoch;
        let mut view = MarkView {
            instrument,
            epoch,
            mark: Fixed::ZERO,
            index: Fixed::ZERO,
            price_1: Fixed::ZERO,
            price_2: Fixed::ZERO,
            price_3: Fixed::ZERO,
            basis_ema: Fixed::ZERO,
            funding_rate: Fixed::ZERO,
            next_funding_ms: 0,
            open_interest: Fixed::ZERO,
            insurance_balance: Fixed::ZERO,
            funding_epoch: 0,
            timestamp_ms: now_ms,
            healthy: false,
            reason: String::new(),
            sources: Vec::new(),
        };

        let fresh: Vec<&VenueQuote> = quotes
            .iter()
            .filter(|quote| {
                quote.index > Fixed::ZERO
                    && quote.bid > Fixed::ZERO
                    && quote.ask > Fixed::ZERO
                    && quote.ask >= quote.bid
                    && now_ms.saturating_sub(quote.timestamp_ms) <= config.max_age_ms
            })
            .collect();
        if fresh.is_empty() {
            view.reason = "no fresh index sources".to_string();
            return view;
        }

        let raw_index = median_fixed(fresh.iter().map(|quote| quote.index));
        let accepted: Vec<&VenueQuote> = fresh
            .into_iter()
            .filter(|quote| {
                deviation_bps(quote.index, raw_index) <= config.max_source_deviation_bps as i128
            })
            .collect();
        if accepted.len() < config.min_sources {
            view.reason = format!(
                "source quorum {} < {} after outlier filter",
                accepted.len(),
                config.min_sources
            );
            return view;
        }

        let index = median_fixed(accepted.iter().map(|quote| quote.index));
        let bid = median_fixed(accepted.iter().map(|quote| quote.bid));
        let ask = median_fixed(accepted.iter().map(|quote| quote.ask));
        let last = median_fixed(accepted.iter().map(|quote| quote.last));
        let funding_rate = median_fixed(accepted.iter().map(|quote| quote.funding_rate));
        let next_funding_ms = median_u64(accepted.iter().map(|quote| quote.next_funding_ms));
        if index <= Fixed::ZERO {
            view.reason = "index is not positive".to_string();
            return view;
        }

        let mid = (bid + ask) / Fixed::from_units(2);
        let basis = mid - index;
        let basis_ema = match self.basis_ema {
            Some(previous) => previous + (basis - previous) * config.basis_alpha,
            None => basis,
        };
        self.basis_ema = Some(basis_ema);

        let time_to_funding =
            time_to_funding_fixed(next_funding_ms, now_ms, config.funding_interval_ms);
        let price_1 = index + basis_ema;
        let price_2 = index * (Fixed::from_units(1) + funding_rate * time_to_funding);
        let price_3 = median3(bid, ask, last);
        let mark = median3(price_1, price_2, price_3);

        let diverged = deviation_bps(mark, index) > config.max_mark_deviation_bps as i128;
        view.mark = mark;
        view.index = index;
        view.price_1 = price_1;
        view.price_2 = price_2;
        view.price_3 = price_3;
        view.basis_ema = basis_ema;
        view.funding_rate = funding_rate;
        view.next_funding_ms = next_funding_ms;
        view.sources = accepted.iter().map(|quote| quote.venue.clone()).collect();
        view.healthy = !diverged;
        if diverged {
            view.reason = format!(
                "mark/index deviation {} bps exceeds {}",
                deviation_bps(mark, index),
                config.max_mark_deviation_bps
            );
        }
        view
    }
}

fn time_to_funding_fixed(next_funding_ms: u64, now_ms: u64, interval_ms: u64) -> Fixed {
    if next_funding_ms == 0 || interval_ms == 0 {
        return Fixed::ZERO;
    }
    let remaining = next_funding_ms.saturating_sub(now_ms).min(interval_ms);
    Fixed::from_units(remaining as i128) / Fixed::from_units(interval_ms.max(1) as i128)
}

fn deviation_bps(value: Fixed, reference: Fixed) -> i128 {
    if reference <= Fixed::ZERO {
        return i128::MAX;
    }
    (value - reference).abs().raw().saturating_mul(BPS) / reference.raw()
}

fn median_fixed(values: impl Iterator<Item = Fixed>) -> Fixed {
    let mut values: Vec<Fixed> = values.collect();
    if values.is_empty() {
        return Fixed::ZERO;
    }
    values.sort();
    let mid = values.len() / 2;
    if values.len().is_multiple_of(2) {
        (values[mid - 1] + values[mid]) / Fixed::from_units(2)
    } else {
        values[mid]
    }
}

fn median_u64(values: impl Iterator<Item = u64>) -> u64 {
    let mut values: Vec<u64> = values.collect();
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    values[values.len() / 2]
}

fn median3(a: Fixed, b: Fixed, c: Fixed) -> Fixed {
    median_fixed([a, b, c].into_iter())
}

/// Deterministic trigger decision id: retries of the same mark/conditional
/// observation are idempotent in the ledger.
pub fn trigger_decision_id(
    instrument: u32,
    order_id: u128,
    trigger_kind: TriggerKind,
    mark_epoch: u64,
) -> u128 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&instrument.to_le_bytes());
    hasher.update(&order_id.to_le_bytes());
    hasher.update(trigger_kind.as_str().as_bytes());
    hasher.update(&mark_epoch.to_le_bytes());
    let hash = hasher.finalize();
    // Keep the id inside the JSON-safe integer range: the read API returns
    // conditionals/decisions as JSON and serde_json rejects a full-width u128.
    u128::from(u64::from_le_bytes(
        hash.as_bytes()[..8].try_into().expect("8-byte hash"),
    ))
    .max(1)
}

/// Maximum `triggerable` pages one mark pass drains. Each page is capped by
/// the caller's `--trigger-limit`; the pass stops earlier when a page makes no
/// progress or is short.
const MAX_TRIGGER_PAGES: usize = 8;

/// Run one mark-trigger pass over the conditional index.
///
/// The caller owns freshness/source-health policy; this helper only refuses a
/// view explicitly marked unhealthy. Each crossed conditional gets a
/// deterministic decision id and an exact `mark_epoch`/`mark`; the ledger
/// rejects stale position sequences or a stale epoch and the next pass
/// re-reads.
pub async fn trigger_once(
    client: &PerpLedgerClient,
    instrument: u32,
    mark: &MarkView,
    limit: usize,
) -> Result<usize, ClientError> {
    if !mark.healthy || mark.mark <= Fixed::ZERO {
        return Ok(0);
    }
    let mut triggered = 0usize;
    let mut positions: HashMap<u64, u64> = HashMap::new();
    // A 256-conditional burst is two 128-command batches. The page loop lets a
    // larger `--trigger-limit` drain without one RPC per conditional.
    for _ in 0..MAX_TRIGGER_PAGES {
        let conditionals = client.triggerable(instrument, mark.mark, limit).await?;
        if conditionals.is_empty() {
            break;
        }
        let page_len = conditionals.len();
        let mut commands = Vec::with_capacity(page_len);
        for conditional in conditionals {
            if conditional.state != "pending" || conditional.trigger_source != "mark" {
                continue;
            }
            let Ok(order_id) = conditional.id.parse::<u128>() else {
                tracing::warn!(
                    conditional = %conditional.id,
                    "mark trigger skipped malformed conditional id"
                );
                continue;
            };
            let trigger_kind = match conditional.trigger_kind.as_str() {
                "take_profit" => TriggerKind::TakeProfit,
                "stop_loss" => TriggerKind::StopLoss,
                other => {
                    tracing::warn!(
                        conditional = %conditional.id,
                        trigger_kind = other,
                        "mark trigger skipped unsupported trigger kind"
                    );
                    continue;
                }
            };
            let position_seq = if let Some(seq) = positions.get(&conditional.user) {
                *seq
            } else {
                let seq = client
                    .position(conditional.user, instrument)
                    .await?
                    .map_or(0, |view| view.position.updated_seq);
                positions.insert(conditional.user, seq);
                seq
            };
            let decision_id = trigger_decision_id(instrument, order_id, trigger_kind, mark.epoch);
            commands.push(PerpCommand::TriggerPerpConditional {
                decision_id,
                order_id,
                trigger_kind,
                position_seq,
                mark_epoch: mark.epoch,
                mark: mark.mark,
                reason: "mark_trigger".to_string(),
                evidence: "perp-mark".to_string(),
            });
        }
        if commands.is_empty() {
            break;
        }
        let before = triggered;
        for chunk in commands.chunks(MAX_BATCH_COMMANDS) {
            let responses = client.submit_batch(chunk).await?;
            if responses.len() != chunk.len() {
                tracing::warn!(
                    expected = chunk.len(),
                    actual = responses.len(),
                    "mark trigger batch response mismatch"
                );
                continue;
            }
            for (command, response) in chunk.iter().zip(responses) {
                let order_id = match command {
                    PerpCommand::TriggerPerpConditional { order_id, .. } => *order_id,
                    _ => continue,
                };
                match response.outcome {
                    PerpOutcome::Triggered { .. } => triggered += 1,
                    PerpOutcome::Rejected { code } => {
                        tracing::debug!(
                            conditional = order_id,
                            code = code.as_str(),
                            "mark trigger deferred"
                        );
                    }
                    other => {
                        tracing::warn!(
                            conditional = order_id,
                            ?other,
                            "unexpected mark trigger response"
                        );
                    }
                }
            }
        }
        if triggered == before || page_len < limit {
            break;
        }
    }
    Ok(triggered)
}

/// Parse a normalized source document: `{"quotes":[...]}` or a bare array.
pub fn parse_quotes(raw: &[u8]) -> Result<Vec<VenueQuote>, String> {
    if let Ok(document) = serde_json::from_slice::<QuoteDocument>(raw) {
        return Ok(document.quotes);
    }
    serde_json::from_slice::<Vec<VenueQuote>>(raw)
        .map_err(|error| format!("parse mark quotes: {error}"))
}

/// Deterministic mock venue parameters for the lab and tests.
#[derive(Debug, Clone, Copy)]
pub struct MockQuoteSpec {
    pub index: Fixed,
    pub bid: Fixed,
    pub ask: Fixed,
    pub last: Fixed,
    pub funding_rate: Fixed,
    pub next_funding_ms: u64,
    pub venues: usize,
}

/// Generate deterministic mock venue observations for the lab.
///
/// The spread is tiny and the same index is used by all venues so the tests
/// and the OrbStack demo have a healthy three-source mark at the configured
/// price. The timestamp is always `now_ms`, so the view stays fresh.
pub fn mock_quotes(spec: &MockQuoteSpec, now_ms: u64) -> Vec<VenueQuote> {
    let names = ["binance", "okx", "bybit"];
    (0..spec.venues.max(1))
        .map(|position| VenueQuote {
            venue: names[position % names.len()].to_string(),
            index: spec.index,
            bid: spec.bid,
            ask: spec.ask,
            last: spec.last,
            funding_rate: spec.funding_rate,
            next_funding_ms: spec.next_funding_ms,
            timestamp_ms: now_ms,
        })
        .collect()
}

/// Exchange payloads mix string decimals (OKX/Bybit) and JSON numbers
/// (Binance). Parse both without going through `f64`: `Value::to_string`
/// preserves the number's source text, so 18-decimal values stay exact.
fn value_fixed(value: &Value, field: &str) -> Option<Fixed> {
    let value = value.get(field)?;
    if let Some(text) = value.as_str() {
        return text.parse::<Fixed>().ok();
    }
    value
        .is_number()
        .then(|| value.to_string().parse::<Fixed>().ok())
        .flatten()
}

fn value_u64(value: &Value, field: &str) -> Option<u64> {
    let value = value.get(field)?;
    if let Some(text) = value.as_str() {
        return text.parse::<u64>().ok();
    }
    value
        .is_number()
        .then(|| value.to_string().parse::<u64>().ok())
        .flatten()
}

fn first_data(value: &Value) -> Option<&Value> {
    value.get("data")?.as_array()?.first()
}

/// Parse the three Binance payloads (`premiumIndex`, `bookTicker`, `ticker/price`).
pub fn binance_quote(
    premium: &Value,
    book: &Value,
    ticker: &Value,
    timestamp_ms: u64,
) -> Option<VenueQuote> {
    Some(VenueQuote {
        venue: "binance".to_string(),
        index: value_fixed(premium, "indexPrice")?,
        bid: value_fixed(book, "bidPrice")?,
        ask: value_fixed(book, "askPrice")?,
        last: value_fixed(ticker, "price")?,
        funding_rate: value_fixed(premium, "lastFundingRate").unwrap_or(Fixed::ZERO),
        next_funding_ms: value_u64(premium, "nextFundingTime").unwrap_or(0),
        timestamp_ms,
    })
}

/// Parse OKX `mark-price`, `index-ticker`, `ticker` and `funding-rate` payloads.
pub fn okx_quote(
    mark: &Value,
    index: &Value,
    ticker: &Value,
    funding: &Value,
    timestamp_ms: u64,
) -> Option<VenueQuote> {
    let _mark = first_data(mark)?;
    let index = first_data(index)?;
    let ticker = first_data(ticker)?;
    let funding = first_data(funding);
    Some(VenueQuote {
        venue: "okx".to_string(),
        index: value_fixed(index, "idxPx")?,
        bid: value_fixed(ticker, "bidPx")?,
        ask: value_fixed(ticker, "askPx")?,
        last: value_fixed(ticker, "last")?,
        funding_rate: funding
            .and_then(|value| value_fixed(value, "fundingRate"))
            .unwrap_or(Fixed::ZERO),
        next_funding_ms: funding
            .and_then(|value| value_u64(value, "nextFundingTime"))
            .unwrap_or(0),
        timestamp_ms,
    })
}

/// Parse a Bybit `/v5/market/tickers` payload.
pub fn bybit_quote(tickers: &Value, timestamp_ms: u64) -> Option<VenueQuote> {
    let list = tickers.get("result")?.get("list")?.as_array()?;
    let item = list.first()?;
    Some(VenueQuote {
        venue: "bybit".to_string(),
        index: value_fixed(item, "indexPrice")?,
        bid: value_fixed(item, "bid1Price")?,
        ask: value_fixed(item, "ask1Price")?,
        last: value_fixed(item, "lastPrice")?,
        funding_rate: value_fixed(item, "fundingRate").unwrap_or(Fixed::ZERO),
        next_funding_ms: value_u64(item, "nextFundingTime").unwrap_or(0),
        timestamp_ms,
    })
}

/// Parse a Gate.io USD-margined futures ticker and contract payload.
///
/// The ticker carries the index, best bid/ask, last and funding rate; the
/// contract carries the next funding boundary in seconds. Gate is a useful
/// fallback in labs where the other venues are only reachable through a proxy.
pub fn gate_quote(ticker: &Value, contract: &Value, timestamp_ms: u64) -> Option<VenueQuote> {
    let item = ticker.as_array()?.first()?;
    let next_funding_ms = value_u64(contract, "funding_next_apply")
        .map(|seconds| seconds.saturating_mul(1_000))
        .unwrap_or(0);
    Some(VenueQuote {
        venue: "gate".to_string(),
        index: value_fixed(item, "index_price")?,
        bid: value_fixed(item, "highest_bid")?,
        ask: value_fixed(item, "lowest_ask")?,
        last: value_fixed(item, "last")?,
        funding_rate: value_fixed(item, "funding_rate")
            .or_else(|| value_fixed(item, "funding_rate_indicative"))
            .unwrap_or(Fixed::ZERO),
        next_funding_ms,
        timestamp_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> MarkConfig {
        MarkConfig {
            min_sources: 2,
            max_source_deviation_bps: 500,
            max_mark_deviation_bps: 500,
            funding_interval_ms: 8 * 60 * 60 * 1000,
            basis_alpha: Fixed::from_raw(SCALE / 5),
            max_age_ms: 5_000,
        }
    }

    fn quote(venue: &str, index: &str, bid: &str, ask: &str, last: &str, ts: u64) -> VenueQuote {
        VenueQuote {
            venue: venue.to_string(),
            index: index.parse().unwrap(),
            bid: bid.parse().unwrap(),
            ask: ask.parse().unwrap(),
            last: last.parse().unwrap(),
            funding_rate: "0.0001".parse().unwrap(),
            next_funding_ms: ts + 60 * 60 * 1000,
            timestamp_ms: ts,
        }
    }

    #[test]
    fn three_reference_median_is_the_mark() {
        let mut engine = MarkEngine::new();
        let now = 1_000_000;
        let quotes = vec![
            quote("binance", "60000", "59990", "60010", "60000", now),
            quote("okx", "60000", "59990", "60010", "60000", now),
            quote("bybit", "60000", "59990", "60010", "60000", now),
        ];
        let view = engine.observe(1, &quotes, &config(), now);
        assert!(view.healthy, "{view:?}");
        assert_eq!(view.index, "60000".parse::<Fixed>().unwrap());
        assert_eq!(view.mark, "60000".parse::<Fixed>().unwrap());
        assert_eq!(view.sources.len(), 3);
        assert_eq!(view.next_funding_ms, now + 60 * 60 * 1000);
        assert!(view.epoch >= now);
    }

    #[test]
    fn outlier_source_is_filtered() {
        let mut engine = MarkEngine::new();
        let now = 2_000_000;
        let quotes = vec![
            quote("binance", "60000", "59990", "60010", "60000", now),
            quote("okx", "60000", "59990", "60010", "60000", now),
            quote("bybit", "70000", "69990", "70010", "70000", now),
        ];
        let view = engine.observe(1, &quotes, &config(), now);
        assert!(view.healthy, "{view:?}");
        assert_eq!(view.index, "60000".parse::<Fixed>().unwrap());
        assert_eq!(view.sources, ["binance", "okx"]);
    }

    #[test]
    fn stale_or_quorumless_sources_are_unhealthy() {
        let mut engine = MarkEngine::new();
        let now = 3_000_000;
        let quotes = vec![
            quote("binance", "60000", "59990", "60010", "60000", now - 10_000),
            quote("okx", "60000", "59990", "60010", "60000", now - 10_000),
        ];
        let view = engine.observe(1, &quotes, &config(), now);
        assert!(!view.healthy);
        assert!(view.reason.contains("fresh"));

        let quotes = vec![
            quote("binance", "60000", "59990", "60010", "60000", now),
            quote("okx", "60000", "59990", "60010", "60000", now),
            quote("bybit", "70000", "69990", "70010", "70000", now),
        ];
        let mut strict = config();
        strict.min_sources = 3;
        let view = engine.observe(1, &quotes, &strict, now);
        assert!(!view.healthy);
        assert!(view.reason.contains("quorum"));
    }

    #[test]
    fn funding_time_reference_uses_the_remaining_fraction() {
        let mut engine = MarkEngine::new();
        let now = 4_000_000;
        let mut quotes = vec![
            quote("binance", "60000", "59990", "60010", "60000", now),
            quote("okx", "60000", "59990", "60010", "60000", now),
            quote("bybit", "60000", "59990", "60010", "60000", now),
        ];
        // Half an 8h interval remains; 0.0001 funding rate adds ~3 units.
        for quote in &mut quotes {
            quote.next_funding_ms = now + 4 * 60 * 60 * 1000;
        }
        let view = engine.observe(1, &quotes, &config(), now);
        assert!(view.healthy, "{view:?}");
        assert!(view.price_2 > view.index);
    }

    #[test]
    fn binance_okx_bybit_fixtures_parse_to_a_mark() {
        let now = 5_000_000;
        let binance_premium = serde_json::json!({
            "symbol": "BTCUSDT",
            "markPrice": "60001.00",
            "indexPrice": "60000.00",
            "lastFundingRate": "0.00010000",
            "nextFundingTime": now + 3_600_000u64
        });
        let binance_book = serde_json::json!({
            "bidPrice": "59990.00", "askPrice": "60010.00"
        });
        let binance_ticker = serde_json::json!({ "price": "60000.00" });
        let okx_mark = serde_json::json!({"data":[{"markPx":"60001.50","ts":now.to_string()}]});
        let okx_index = serde_json::json!({"data":[{"idxPx":"60000.50","ts":now.to_string()}]});
        let okx_ticker = serde_json::json!({"data":[{"bidPx":"59991.00","askPx":"60011.00","last":"60001.00","ts":now.to_string()}]});
        let okx_funding = serde_json::json!({"data":[{"fundingRate":"0.00010000","nextFundingTime":(now+3_600_000u64).to_string(),"ts":now.to_string()}]});
        let bybit = serde_json::json!({"result":{"list":[{
            "markPrice":"60002.00","indexPrice":"60001.00",
            "bid1Price":"59992.00","ask1Price":"60012.00",
            "lastPrice":"60002.00","fundingRate":"0.00010000",
            "nextFundingTime":(now+3_600_000u64).to_string()
        }]}});
        let quotes = vec![
            binance_quote(&binance_premium, &binance_book, &binance_ticker, now).unwrap(),
            okx_quote(&okx_mark, &okx_index, &okx_ticker, &okx_funding, now).unwrap(),
            bybit_quote(&bybit, now).unwrap(),
        ];
        assert_eq!(quotes[0].index, "60000".parse::<Fixed>().unwrap());
        // Binance sends `nextFundingTime` as a JSON number, OKX/Bybit as a
        // string; both must parse exactly.
        assert_eq!(quotes[0].next_funding_ms, now + 3_600_000);
        assert_eq!(quotes[0].funding_rate, "0.0001".parse::<Fixed>().unwrap());
        assert_eq!(quotes[0].next_funding_ms, now + 3_600_000);
        assert_eq!(quotes[1].index, "60000.5".parse::<Fixed>().unwrap());
        assert_eq!(quotes[1].funding_rate, "0.0001".parse::<Fixed>().unwrap());
        assert_eq!(quotes[2].index, "60001".parse::<Fixed>().unwrap());
        let mut engine = MarkEngine::new();
        let view = engine.observe(1, &quotes, &config(), now);
        assert!(view.healthy, "{view:?}");
        assert_eq!(view.sources.len(), 3);
        assert!(view.mark > view.index);
    }

    #[test]
    fn gate_fixture_parses_to_a_quote() {
        let now = 6_000_000;
        let ticker = serde_json::json!([{
            "last": "46140.6",
            "funding_rate_indicative": "-0.0000428",
            "index_price": "46161.24",
            "contract": "BTC_USDT",
            "funding_rate": "-0.0000428",
            "mark_price": "46140.6",
            "highest_bid": "46126.6",
            "lowest_ask": "46126.7",
            "cur_time": now
        }]);
        let contract = serde_json::json!({
            "name": "BTC_USDT",
            "funding_next_apply": 1_796_630_400u64,
            "funding_interval": 28_800u64
        });
        let quote = gate_quote(&ticker, &contract, now).unwrap();
        assert_eq!(quote.venue, "gate");
        assert_eq!(quote.index, "46161.24".parse::<Fixed>().unwrap());
        assert_eq!(quote.bid, "46126.6".parse::<Fixed>().unwrap());
        assert_eq!(quote.ask, "46126.7".parse::<Fixed>().unwrap());
        assert_eq!(quote.last, "46140.6".parse::<Fixed>().unwrap());
        assert_eq!(quote.funding_rate, "-0.0000428".parse::<Fixed>().unwrap());
        assert_eq!(quote.next_funding_ms, 1_796_630_400_000);
        assert_eq!(quote.timestamp_ms, now);
    }

    #[test]
    fn trigger_decision_ids_are_deterministic() {
        let first = trigger_decision_id(1, 42, TriggerKind::TakeProfit, 7);
        assert_eq!(
            first,
            trigger_decision_id(1, 42, TriggerKind::TakeProfit, 7)
        );
        assert_ne!(first, trigger_decision_id(1, 42, TriggerKind::StopLoss, 7));
        assert_ne!(
            first,
            trigger_decision_id(1, 42, TriggerKind::TakeProfit, 8)
        );
    }

    /// The worked example in `docs/perp/MARK_PRICE.md`; keep the two in sync.
    #[test]
    fn documented_worked_example_matches_to_the_last_decimal() {
        let mut engine = MarkEngine::new();
        let now = 7_000_000;
        let mut quotes = vec![
            quote("binance", "60000", "59990", "60010", "60001", now),
            quote("okx", "60000", "59990", "60010", "60001", now),
            quote("bybit", "60000", "59990", "60010", "60001", now),
        ];
        for quote in &mut quotes {
            quote.next_funding_ms = now + 4 * 60 * 60 * 1000;
        }
        let view = engine.observe(1, &quotes, &config(), now);
        assert_eq!(view.index, "60000".parse::<Fixed>().unwrap());
        assert_eq!(view.price_1, "60000".parse::<Fixed>().unwrap());
        assert_eq!(view.price_2, "60003".parse::<Fixed>().unwrap());
        assert_eq!(view.price_3, "60001".parse::<Fixed>().unwrap());
        assert_eq!(view.mark, "60001".parse::<Fixed>().unwrap());

        // A +10 basis moves P1 by alpha * basis = +2.
        let now = now + 1_000;
        let mut quotes = vec![
            quote("binance", "60000", "60000", "60020", "60001", now),
            quote("okx", "60000", "60000", "60020", "60001", now),
            quote("bybit", "60000", "60000", "60020", "60001", now),
        ];
        for quote in &mut quotes {
            quote.next_funding_ms = now + 4 * 60 * 60 * 1000;
        }
        let view = engine.observe(1, &quotes, &config(), now);
        assert_eq!(view.basis_ema, "2".parse::<Fixed>().unwrap());
        assert_eq!(view.price_1, "60002".parse::<Fixed>().unwrap());
        assert_eq!(view.price_2, "60003".parse::<Fixed>().unwrap());
        assert_eq!(view.price_3, "60001".parse::<Fixed>().unwrap());
        assert_eq!(view.mark, "60002".parse::<Fixed>().unwrap());
        assert!(view.healthy, "{view:?}");
    }

    #[test]
    fn mock_quotes_are_fresh_and_deterministic() {
        let now = 6_000_000;
        let quotes = mock_quotes(
            &MockQuoteSpec {
                index: "60000".parse().unwrap(),
                bid: "59990".parse().unwrap(),
                ask: "60010".parse().unwrap(),
                last: "60000".parse().unwrap(),
                funding_rate: "0.0001".parse().unwrap(),
                next_funding_ms: now + 3_600_000,
                venues: 3,
            },
            now,
        );
        assert_eq!(quotes.len(), 3);
        assert!(quotes.iter().all(|quote| quote.timestamp_ms == now));
        assert_eq!(quotes[0].venue, "binance");
        assert_eq!(quotes[2].venue, "bybit");
    }
}
