//! Delivery index/mark and settlement-window support.
//!
//! The delivery mark is an off-ledger, multi-contract observation. For V1 the
//! lab/delivery formula publishes `mark = index` while keeping the full
//! perp-compatible `MarkView` payload (`price1..price3`, `basisEma`, funding
//! fields pinned to zero because delivery has no funding). The service also
//! maintains a rolling settlement sample window per contract: the arithmetic
//! mean of one-second index observations over the contract's settlement window
//! (30 minutes / 1,800 samples by default).
//!
//! Mark ticks are never written to the ledger. Only coarse `SetMarkCheckpoint`
//! records and accepted risk decisions are replicated; consumers read the live
//! view from this service over HTTP.

use std::collections::BTreeMap;
use std::collections::VecDeque;

use matchengine_raft::order_book::Fixed;
use serde::Deserialize;
use serde::Deserializer;
use serde::Serialize;
use serde::de;
use serde_json::Value;

/// Default settlement sample window (30 minutes).
pub const DEFAULT_SETTLEMENT_WINDOW_MS: u64 = 1_800_000;
/// Default minimum settlement samples (one per second over 30 minutes).
pub const DEFAULT_SETTLEMENT_SAMPLES: u32 = 1_800;
/// Default quote asset for a base-only contract/symbol definition.
pub const DEFAULT_QUOTE: &str = "USDT";
/// Basis points denominator.
pub const BPS: i128 = 10_000;

/// A delivery contract whose mark/index is published by the service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContractMarkConfig {
    pub contract: u32,
    pub base: String,
    #[serde(default = "default_quote")]
    pub quote: String,
    #[serde(
        default,
        alias = "mock_index",
        deserialize_with = "deserialize_optional_fixed"
    )]
    pub mock_index: Option<Fixed>,
}

impl ContractMarkConfig {
    pub fn new(contract: u32, base: impl Into<String>, quote: impl Into<String>) -> Self {
        Self {
            contract,
            base: base.into(),
            quote: quote.into(),
            mock_index: None,
        }
    }

    pub fn symbol(&self) -> String {
        format!(
            "{}{}",
            self.base.trim().to_ascii_uppercase(),
            self.quote.trim().to_ascii_uppercase()
        )
    }
}

fn default_quote() -> String {
    DEFAULT_QUOTE.to_string()
}

fn deserialize_optional_fixed<'de, D>(deserializer: D) -> Result<Option<Fixed>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => text
            .trim()
            .parse::<Fixed>()
            .map(Some)
            .map_err(de::Error::custom),
        Some(Value::Number(number)) => number
            .to_string()
            .parse::<Fixed>()
            .map(Some)
            .map_err(de::Error::custom),
        Some(_) => Err(de::Error::custom(
            "mockIndex must be a decimal string or number",
        )),
    }
}

/// Parses a contracts file: a bare JSON array of [`ContractMarkConfig`] or an
/// object containing a `contracts` array.
pub fn parse_contract_configs(raw: &str) -> Result<Vec<ContractMarkConfig>, String> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Document {
        Bare(Vec<ContractMarkConfig>),
        Wrapped { contracts: Vec<ContractMarkConfig> },
    }
    let document: Document =
        serde_json::from_str(raw).map_err(|error| format!("parse contracts file: {error}"))?;
    let configs = match document {
        Document::Bare(configs) => configs,
        Document::Wrapped { contracts } => contracts,
    };
    if configs.is_empty() {
        return Err("contracts file contains no contracts".to_string());
    }
    Ok(configs)
}

/// Splits a symbol such as `BTC/USDT`, `BTCUSDT` or `BTC` into `(base, quote)`.
pub fn split_symbol(symbol: &str, default_quote: &str) -> (String, String) {
    let trimmed = symbol.trim();
    for separator in ['/', '-', '_'] {
        if let Some((base, quote)) = trimmed.split_once(separator) {
            let base = base.trim();
            let quote = quote.trim();
            if !base.is_empty() && !quote.is_empty() {
                return (base.to_ascii_uppercase(), quote.to_ascii_uppercase());
            }
        }
    }
    let upper = trimmed.to_ascii_uppercase();
    for quote in ["USDT", "USDC", "BUSD", "USD"] {
        if upper.len() > quote.len() && upper.ends_with(quote) {
            return (
                upper[..upper.len() - quote.len()].to_string(),
                quote.to_string(),
            );
        }
    }
    (
        if upper.is_empty() {
            "BTC".to_string()
        } else {
            upper
        },
        default_quote.trim().to_ascii_uppercase(),
    )
}

/// The published mark observation. Field names and serialization mirror
/// `perp_ledger::mark::MarkView`; delivery-specific fields carry zero/no
/// funding values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkView {
    /// Delivery contract id (the perp-compatible `instrument` field).
    pub instrument: u32,
    /// Monotonic observation epoch (also used as the checkpoint epoch).
    pub epoch: u64,
    pub mark: Fixed,
    pub index: Fixed,
    #[serde(alias = "price_1")]
    pub price_1: Fixed,
    #[serde(alias = "price_2")]
    pub price_2: Fixed,
    #[serde(alias = "price_3")]
    pub price_3: Fixed,
    #[serde(alias = "basis_ema")]
    pub basis_ema: Fixed,
    #[serde(alias = "funding_rate")]
    pub funding_rate: Fixed,
    /// Next funding boundary; always 0 for delivery (no funding).
    #[serde(default, alias = "next_funding_ms")]
    pub next_funding_ms: u64,
    /// Replicated open interest observed alongside the mark (base units).
    #[serde(default, alias = "open_interest")]
    pub open_interest: Fixed,
    /// Insurance-pool balance observed alongside the mark.
    #[serde(default, alias = "insurance_balance")]
    pub insurance_balance: Fixed,
    /// Replicated funding epoch; always 0 for delivery (no funding).
    #[serde(default, alias = "funding_epoch")]
    pub funding_epoch: u64,
    #[serde(alias = "timestamp_ms")]
    pub timestamp_ms: u64,
    pub healthy: bool,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub sources: Vec<String>,
    /// True when the publisher runs in live mode. Live views must carry a
    /// non-mock source; `mock` is only valid in deterministic offline mode.
    #[serde(default)]
    pub live: bool,
}

impl MarkView {
    /// Build the V1 delivery view where mark equals the observed index.
    #[allow(clippy::too_many_arguments)]
    pub fn from_index(
        contract: u32,
        epoch: u64,
        index: Fixed,
        timestamp_ms: u64,
        healthy: bool,
        reason: impl Into<String>,
        sources: Vec<String>,
    ) -> Self {
        Self {
            instrument: contract,
            epoch,
            mark: index,
            index,
            price_1: index,
            price_2: index,
            price_3: index,
            basis_ema: Fixed::ZERO,
            funding_rate: Fixed::ZERO,
            next_funding_ms: 0,
            open_interest: Fixed::ZERO,
            insurance_balance: Fixed::ZERO,
            funding_epoch: 0,
            timestamp_ms,
            healthy,
            reason: reason.into(),
            sources,
            live: false,
        }
    }

    pub fn with_live(mut self, live: bool) -> Self {
        self.live = live;
        self
    }

    /// True when at least one named source is a non-mock venue.
    pub fn has_live_source(&self) -> bool {
        self.sources.iter().any(|source| {
            let source = source.trim();
            !source.is_empty() && !source.eq_ignore_ascii_case("mock")
        })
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

/// Rolling arithmetic-mean settlement window for one contract.
#[derive(Debug, Clone)]
pub struct SettlementWindow {
    window_ms: u64,
    min_samples: u32,
    samples: VecDeque<(u64, Fixed)>,
}

impl SettlementWindow {
    pub fn new(window_ms: u64, min_samples: u32) -> Self {
        Self {
            window_ms: window_ms.max(1),
            min_samples,
            samples: VecDeque::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn window_ms(&self) -> u64 {
        self.window_ms
    }

    pub fn min_samples(&self) -> u32 {
        self.min_samples
    }

    /// Record one index observation at `timestamp_ms`, pruning samples older
    /// than the configured rolling window.
    pub fn observe(&mut self, timestamp_ms: u64, index: Fixed) {
        if index <= Fixed::ZERO {
            return;
        }
        self.samples.push_back((timestamp_ms, index));
        let cutoff = timestamp_ms.saturating_sub(self.window_ms);
        while self
            .samples
            .front()
            .is_some_and(|(sample_ts, _)| *sample_ts < cutoff)
        {
            self.samples.pop_front();
        }
        // Bound memory if a caller configures an unusually long window.
        let hard_cap = (self.window_ms / 1_000).saturating_add(64).max(4_096);
        while self.samples.len() > hard_cap as usize {
            self.samples.pop_front();
        }
    }

    /// The settlement view at `now_ms`. `healthy` requires a positive mean,
    /// at least `min_samples` observations and a non-empty time window.
    pub fn view(&self, contract: u32, now_ms: u64, sources: Vec<String>) -> SettlementView {
        let sample_count = u32::try_from(self.samples.len()).unwrap_or(u32::MAX);
        let price = if self.samples.is_empty() {
            Fixed::ZERO
        } else {
            let total: i128 = self.samples.iter().map(|(_, index)| index.raw()).sum();
            Fixed::from_raw(total / self.samples.len() as i128)
        };
        let window_start_ms = self.samples.front().map_or(0, |(ts, _)| *ts);
        let latest = self.samples.back().map_or(now_ms, |(ts, _)| *ts);
        let window_end_ms = now_ms.max(latest).max(window_start_ms.saturating_add(1));
        let healthy = !self.samples.is_empty()
            && price > Fixed::ZERO
            && sample_count >= self.min_samples
            && window_end_ms > window_start_ms;
        let evidence = if healthy {
            format!(
                "window_samples={sample_count};window_ms={};mean_index={price}",
                self.window_ms
            )
        } else {
            format!(
                "insufficient settlement samples: {sample_count}/{} in {window_start_ms}..{window_end_ms}",
                self.min_samples
            )
        };
        SettlementView {
            contract,
            price,
            average: price,
            sample_count,
            window_start_ms,
            window_end_ms,
            healthy,
            ready: healthy,
            evidence,
            sources,
            min_samples: self.min_samples,
            window_ms: self.window_ms,
        }
    }
}

/// Response of `GET /v1/settlement/{contract}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettlementView {
    pub contract: u32,
    /// Arithmetic mean of the rolling index window.
    pub price: Fixed,
    /// Alias of `price`, kept for documentation/consumer parity.
    #[serde(default)]
    pub average: Fixed,
    #[serde(alias = "sample_count")]
    pub sample_count: u32,
    #[serde(alias = "window_start_ms")]
    pub window_start_ms: u64,
    #[serde(alias = "window_end_ms")]
    pub window_end_ms: u64,
    pub healthy: bool,
    #[serde(default)]
    pub ready: bool,
    #[serde(default)]
    pub evidence: String,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default, alias = "min_samples")]
    pub min_samples: u32,
    #[serde(default, alias = "window_ms")]
    pub window_ms: u64,
}

impl SettlementView {
    /// True when the window is healthy and meets `required_samples` and has a
    /// non-empty time window. `required_window_ms` is informational (the mark
    /// service owns the configured rolling window); a non-zero value only
    /// rejects a window wider than the caller's allowance plus one interval.
    pub fn qualifies(&self, required_samples: u32, required_window_ms: u64) -> bool {
        let span = self.window_end_ms.saturating_sub(self.window_start_ms);
        self.healthy
            && self.price > Fixed::ZERO
            && self.sample_count >= required_samples
            && self.window_end_ms > self.window_start_ms
            && (required_window_ms == 0 || span <= required_window_ms.saturating_add(60_000))
    }
}

/// HTTP client for the `delivery-mark` publisher. Expiry and liquidation
/// workers read live marks/settlement views from here; the ledger only
/// receives decisions and coarse checkpoints.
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

    pub async fn view(&self, contract: u32) -> Result<Option<MarkView>, String> {
        let response = self
            .http
            .get(format!("{}/v1/mark/{contract}", self.base))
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

    pub async fn settlement(&self, contract: u32) -> Result<Option<SettlementView>, String> {
        let response = self
            .http
            .get(format!("{}/v1/settlement/{contract}", self.base))
            .send()
            .await
            .map_err(|error| format!("mark settlement service: {error}"))?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(format!(
                "mark settlement service returned {}",
                response.status()
            ));
        }
        response
            .json::<SettlementView>()
            .await
            .map(Some)
            .map_err(|error| format!("decode mark settlement response: {error}"))
    }
}

/// Minimal Binance spot/price client used by the live mark mode.
pub struct BinancePriceClient {
    base_url: String,
    http: reqwest::Client,
}

impl BinancePriceClient {
    pub fn new(base_url: &str) -> Result<Self, String> {
        let base_url = base_url.trim_end_matches('/').to_string();
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(4))
            .user_agent("matchengine-delivery-mark/0.1")
            .build()
            .map_err(|error| format!("binance client: {error}"))?;
        Ok(Self { base_url, http })
    }

    /// Fetches `GET /api/v3/ticker/price?symbol=...` and parses the exact
    /// decimal price into `Fixed`.
    pub async fn price(&self, symbol: &str) -> Result<Fixed, String> {
        let url = format!("{}/api/v3/ticker/price?symbol={symbol}", self.base_url);
        let response = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|error| format!("binance {url}: {error}"))?;
        if !response.status().is_success() {
            return Err(format!("binance {url}: HTTP {}", response.status()));
        }
        let value: Value = response
            .json()
            .await
            .map_err(|error| format!("binance {url}: {error}"))?;
        let price = value
            .get("price")
            .and_then(|price| match price {
                Value::String(text) => Some(text.clone()),
                Value::Number(number) => Some(number.to_string()),
                _ => None,
            })
            .ok_or_else(|| format!("binance {url}: missing price field"))?;
        let price = price
            .trim()
            .parse::<Fixed>()
            .map_err(|error| format!("binance {url}: invalid price {price:?}: {error}"))?;
        if price <= Fixed::ZERO {
            return Err(format!("binance {url}: non-positive price {price}"));
        }
        Ok(price)
    }
}

/// One published mark plus its rolling settlement sample window.
#[derive(Debug, Clone)]
pub struct ContractMarkState {
    pub config: ContractMarkConfig,
    pub window: SettlementWindow,
    pub view: Option<MarkView>,
}

impl ContractMarkState {
    pub fn new(config: ContractMarkConfig, window_ms: u64, min_samples: u32) -> Self {
        Self {
            config,
            window: SettlementWindow::new(window_ms, min_samples),
            view: None,
        }
    }
}

/// Shared read model for the HTTP handlers and checkpoint task.
#[derive(Debug, Clone, Default)]
pub struct MarkStore {
    contracts: BTreeMap<u32, ContractMarkState>,
    window_ms: u64,
    min_samples: u32,
}

impl MarkStore {
    pub fn new(
        configs: Vec<ContractMarkConfig>,
        window_ms: u64,
        min_samples: u32,
    ) -> Result<Self, String> {
        if configs.is_empty() {
            return Err("at least one contract is required".to_string());
        }
        let window_ms = window_ms.max(1);
        let min_samples = min_samples.max(1);
        let mut contracts = BTreeMap::new();
        for config in configs {
            if config.contract == 0 {
                return Err("contract id must be positive".to_string());
            }
            if config.base.trim().is_empty() {
                return Err(format!(
                    "contract {} has an empty base asset",
                    config.contract
                ));
            }
            if contracts
                .insert(
                    config.contract,
                    ContractMarkState::new(config.clone(), window_ms, min_samples),
                )
                .is_some()
            {
                return Err(format!("duplicate contract {}", config.contract));
            }
        }
        Ok(Self {
            contracts,
            window_ms,
            min_samples,
        })
    }

    /// Reconcile the configured contract set with a reloaded contracts file.
    /// Existing contract state (rolling settlement window + last view) is kept
    /// under the same id; newly added contracts start fresh and removed
    /// contracts stop being served immediately.
    pub fn sync_configs(
        &mut self,
        configs: &[ContractMarkConfig],
    ) -> Result<(Vec<u32>, Vec<u32>), String> {
        if configs.is_empty() {
            return Err("at least one contract is required".to_string());
        }
        let mut desired = BTreeMap::new();
        for config in configs {
            if config.contract == 0 {
                return Err("contract id must be positive".to_string());
            }
            if config.base.trim().is_empty() {
                return Err(format!(
                    "contract {} has an empty base asset",
                    config.contract
                ));
            }
            if desired.insert(config.contract, config.clone()).is_some() {
                return Err(format!("duplicate contract {}", config.contract));
            }
        }
        let removed: Vec<u32> = self
            .contracts
            .keys()
            .filter(|contract| !desired.contains_key(contract))
            .copied()
            .collect();
        for contract in &removed {
            self.contracts.remove(contract);
        }
        let mut added = Vec::new();
        for (contract, config) in desired {
            if let Some(state) = self.contracts.get_mut(&contract) {
                state.config = config;
            } else {
                self.contracts.insert(
                    contract,
                    ContractMarkState::new(config, self.window_ms, self.min_samples),
                );
                added.push(contract);
            }
        }
        Ok((added, removed))
    }

    pub fn contracts(&self) -> Vec<u32> {
        self.contracts.keys().copied().collect()
    }

    pub fn configs(&self) -> Vec<ContractMarkConfig> {
        self.contracts
            .values()
            .map(|state| state.config.clone())
            .collect()
    }

    pub fn state(&self, contract: u32) -> Option<&ContractMarkState> {
        self.contracts.get(&contract)
    }

    pub fn state_mut(&mut self, contract: u32) -> Option<&mut ContractMarkState> {
        self.contracts.get_mut(&contract)
    }

    pub fn mark_view(&self, contract: u32) -> Option<MarkView> {
        self.contracts
            .get(&contract)
            .and_then(|state| state.view.clone())
    }

    pub fn mark_views(&self) -> Vec<MarkView> {
        self.contracts
            .values()
            .filter_map(|state| state.view.clone())
            .collect()
    }

    pub fn settlement_view(&self, contract: u32, now_ms: u64) -> Option<SettlementView> {
        let state = self.contracts.get(&contract)?;
        let sources = state
            .view
            .as_ref()
            .map(|view| view.sources.clone())
            .unwrap_or_default();
        Some(state.window.view(contract, now_ms, sources))
    }

    pub fn has_any_view(&self) -> bool {
        self.contracts.values().any(|state| state.view.is_some())
    }

    pub fn any_fresh_healthy(&self, now_ms: u64, max_age_ms: u64) -> bool {
        self.contracts.values().any(|state| {
            state
                .view
                .as_ref()
                .is_some_and(|view| view.fresh_at(now_ms, max_age_ms))
        })
    }

    pub fn checkpoints(&self) -> (u64, Vec<(u32, crate::types::MarkPoint)>) {
        let epoch = self
            .contracts
            .values()
            .filter_map(|state| state.view.as_ref().map(|view| view.epoch))
            .max()
            .unwrap_or(0);
        let marks = self
            .contracts
            .values()
            .filter_map(|state| {
                state
                    .view
                    .as_ref()
                    .filter(|view| view.healthy)
                    .map(|view| (state.config.contract, view.checkpoint()))
            })
            .collect();
        (epoch, marks)
    }
}

/// Current wall-clock milliseconds.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed(value: &str) -> Fixed {
        value.parse().unwrap()
    }

    #[test]
    fn parses_contract_file_with_string_or_numeric_mock_index() {
        let configs = parse_contract_configs(
            r#"[
                {"contract": 1, "base": "BTC", "mockIndex": "60000"},
                {"contract": 2, "base": "ETH", "quote": "USDT", "mockIndex": 3000}
            ]"#,
        )
        .unwrap();
        assert_eq!(configs.len(), 2);
        assert_eq!(configs[0].symbol(), "BTCUSDT");
        assert_eq!(configs[0].mock_index, Some(fixed("60000")));
        assert_eq!(configs[1].quote, "USDT");
        assert_eq!(configs[1].mock_index, Some(fixed("3000")));
    }

    #[test]
    fn split_symbol_handles_common_forms() {
        assert_eq!(
            split_symbol("BTC/USDT", "USDT"),
            ("BTC".to_string(), "USDT".to_string())
        );
        assert_eq!(
            split_symbol("ethusdt", "USDT"),
            ("ETH".to_string(), "USDT".to_string())
        );
        assert_eq!(
            split_symbol("BTC", "USDT"),
            ("BTC".to_string(), "USDT".to_string())
        );
        assert_eq!(
            split_symbol("SOL-USDC", "USDT"),
            ("SOL".to_string(), "USDC".to_string())
        );
    }

    #[test]
    fn mark_view_is_perp_compatible_and_checkpoint_carries_index_and_mark() {
        let view = MarkView::from_index(
            1,
            42,
            fixed("60000"),
            1000,
            true,
            "",
            vec!["mock".to_string()],
        );
        assert_eq!(view.instrument, 1);
        assert_eq!(view.mark, view.index);
        assert_eq!(view.price_1, fixed("60000"));
        assert_eq!(view.funding_rate, Fixed::ZERO);
        assert_eq!(view.next_funding_ms, 0);
        let json = serde_json::to_value(&view).unwrap();
        for key in [
            "instrument",
            "epoch",
            "mark",
            "index",
            "price1",
            "price2",
            "price3",
            "basisEma",
            "fundingRate",
            "nextFundingMs",
            "openInterest",
            "insuranceBalance",
            "fundingEpoch",
            "timestampMs",
            "healthy",
            "reason",
            "sources",
            "live",
        ] {
            assert!(json.get(key).is_some(), "missing key {key}: {json}");
        }
        assert_eq!(view.checkpoint().index, fixed("60000"));
        assert_eq!(view.checkpoint().mark, fixed("60000"));
        assert!(view.fresh_at(1500, 500));
        assert!(!view.fresh_at(1501, 500));
        assert!(!view.has_live_source());
        assert!(view.with_live(true).live);
    }

    #[test]
    fn checkpoints_exclude_unhealthy_views() {
        let configs = vec![ContractMarkConfig {
            contract: 1,
            base: "BTC".to_string(),
            quote: "USDT".to_string(),
            mock_index: Some(fixed("60000")),
        }];
        let mut store = MarkStore::new(configs, 60_000, 1).unwrap();
        let view = MarkView::from_index(
            1,
            1,
            Fixed::ZERO,
            1_000,
            false,
            "binance fetch failed",
            Vec::new(),
        )
        .with_live(true);
        store.state_mut(1).unwrap().view = Some(view);
        let (_, marks) = store.checkpoints();
        assert!(marks.is_empty());
        assert!(!store.any_fresh_healthy(1_000, 60_000));
    }

    #[test]
    fn settlement_window_requires_minimum_samples_and_prunes_old_ones() {
        let mut window = SettlementWindow::new(3_000, 3);
        window.observe(1_000, fixed("100"));
        window.observe(2_000, fixed("103"));
        let view = window.view(1, 2_000, vec!["mock".to_string()]);
        assert!(!view.healthy);
        assert_eq!(view.sample_count, 2);
        assert_eq!(
            view.price,
            Fixed::from_raw((fixed("100").raw() + fixed("103").raw()) / 2)
        );
        window.observe(3_000, fixed("104"));
        let view = window.view(1, 3_000, vec!["mock".to_string()]);
        assert!(view.healthy, "{view:?}");
        assert_eq!(view.sample_count, 3);
        assert_eq!(
            view.price,
            Fixed::from_raw((fixed("100").raw() + fixed("103").raw() + fixed("104").raw()) / 3)
        );
        assert_eq!(view.window_start_ms, 1_000);
        assert_eq!(view.window_end_ms, 3_000);
        // Advancing past the window drops the old samples.
        window.observe(6_001, fixed("110"));
        assert_eq!(window.len(), 1);
    }

    #[test]
    fn empty_settlement_window_is_unhealthy_with_zero_price() {
        let window = SettlementWindow::new(1_000, 1);
        let view = window.view(7, 9_000, Vec::new());
        assert!(!view.healthy);
        assert_eq!(view.sample_count, 0);
        assert_eq!(view.price, Fixed::ZERO);
        assert!(view.window_end_ms > view.window_start_ms);
    }

    #[test]
    fn sync_configs_reloads_contract_set_preserving_existing_state() {
        let configs = vec![
            ContractMarkConfig {
                contract: 1,
                base: "BTC".to_string(),
                quote: "USD".to_string(),
                mock_index: Some(fixed("60000")),
            },
            ContractMarkConfig {
                contract: 2,
                base: "ETH".to_string(),
                quote: "USD".to_string(),
                mock_index: Some(fixed("3000")),
            },
        ];
        let mut store = MarkStore::new(configs, 60_000, 2).unwrap();
        store
            .state_mut(1)
            .unwrap()
            .window
            .observe(1_000, fixed("60100"));
        let view = MarkView::from_index(
            1,
            1,
            fixed("60100"),
            1_000,
            true,
            "",
            vec!["mock".to_string()],
        );
        store.state_mut(1).unwrap().view = Some(view);

        let next = vec![
            ContractMarkConfig {
                contract: 1,
                base: "BTC".to_string(),
                quote: "USD".to_string(),
                mock_index: Some(fixed("60500")),
            },
            ContractMarkConfig {
                contract: 3,
                base: "SOL".to_string(),
                quote: "USD".to_string(),
                mock_index: Some(fixed("150")),
            },
        ];
        let (added, removed) = store.sync_configs(&next).unwrap();
        assert_eq!(added, vec![3]);
        assert_eq!(removed, vec![2]);
        assert_eq!(store.contracts(), vec![1, 3]);
        assert_eq!(store.state(1).unwrap().window.len(), 1);
        assert_eq!(store.state(1).unwrap().config.base, "BTC");
        assert!(store.mark_view(1).is_some());
        assert!(store.mark_view(2).is_none());
        assert!(store.settlement_view(3, 2_000).is_some());
        assert_eq!(store.state(3).unwrap().window.window_ms(), 60_000);
        assert_eq!(store.state(3).unwrap().window.min_samples(), 2);
        assert!(store.sync_configs(&[]).is_err());
        let duplicate = vec![next[0].clone(), next[0].clone()];
        let before = store.contracts();
        assert!(store.sync_configs(&duplicate).is_err());
        assert_eq!(store.contracts(), before);
    }
}
