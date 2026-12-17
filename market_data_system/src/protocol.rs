//! Binance-style stream names, control messages and JSON payloads.

use serde::Deserialize;
use serde_json::json;

use matchengine_raft::market_data::BarRecord;
use matchengine_raft::market_data::BboRecord;
use matchengine_raft::market_data::LifecycleRecord;
use matchengine_raft::market_data::StatusRecord;
use matchengine_raft::market_data::TradeRecord;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::OrderSide;

use crate::config::Config;
use crate::config::SymbolSpec;

/// Depth conflation speed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speed {
    Ms100,
    Ms1000,
}

impl Speed {
    pub fn millis(self) -> u64 {
        match self {
            Speed::Ms100 => 100,
            Speed::Ms1000 => 1_000,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Speed::Ms100 => "100ms",
            Speed::Ms1000 => "1000ms",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "100ms" => Some(Speed::Ms100),
            "1000ms" => Some(Speed::Ms1000),
            _ => None,
        }
    }
}

/// What a stream carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    Trade,
    Sweep,
    BookTicker,
    DepthDiff(Speed),
    DepthPartial {
        levels: usize,
        speed: Speed,
    },
    Kline {
        interval_ms: u64,
    },
    Status,
    Lifecycle,
    /// Perpetual mark/index/funding update (`@markPrice` or `@markPrice@1s`).
    MarkPrice,
    /// Options mark/IV/Greeks update (`<underlying>@optionMarkPrice`).
    OptionMark,
    /// Batched options marks (`<underlying>@optionMarkPrice@batch`): one frame
    /// per pricer tick carrying every contract mark.
    OptionMarkBatch,
    /// Options underlying index array (`!index@arr`).
    IndexArray,
    /// Options contract listing/lifecycle event (`!optionSymbol`).
    OptionSymbol,
    /// Options 24 h rolling ticker (`<symbol>@optionTicker`).
    OptionTicker,
    /// Options open interest (`<underlying>@optionOpenInterest@<exp>`).
    OptionOpenInterest,
    /// All-market 24 h mini ticker array (`!miniTicker@arr`).
    AllMiniTicker,
    /// All-market 24 h ticker array (`!ticker@arr`).
    AllTicker,
}

/// A validated stream subscription.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamSpec {
    /// Canonical stream name, used as the registry key.
    pub key: String,
    /// Client-facing stream name for the combined wrapper. It keeps an
    /// accepted alias (`optionBookTicker`) while `key` points at the engine
    /// feed (`bookTicker`).
    pub display: String,
    /// Canonical symbol part of the name.
    pub symbol: String,
    pub kind: StreamKind,
}

impl StreamSpec {
    /// Book ticker, partial depth and the single-value mark/index streams are
    /// latest-value; everything else is sequenced and must not lose a message
    /// silently. `optionMarkPrice` carries one frame per contract on the same
    /// underlying stream, so it must never be conflated to a single frame.
    pub fn is_latest_value(&self) -> bool {
        matches!(
            self.kind,
            StreamKind::BookTicker
                | StreamKind::DepthPartial { .. }
                | StreamKind::MarkPrice
                | StreamKind::IndexArray
                | StreamKind::OptionSymbol
                | StreamKind::OptionTicker
        )
    }
}

/// A protocol-level rejection, rendered as a Binance-style error object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolError {
    pub code: u32,
    pub message: String,
}

impl ProtocolError {
    pub(crate) fn unknown_stream() -> Self {
        Self {
            code: 0,
            message: "unknown stream".to_string(),
        }
    }
}

/// Normalizes the Binance options stream names onto the engine feed names.
///
/// The engine publishes `trade`/`bookTicker`/`depth...`; official options
/// clients subscribe with `optionTrade`/`optionBookTicker`/`optionDepth...`.
/// Both spellings share one registry key. The symbol part is lowercased to
/// match discovered CR names.
pub fn normalize_stream_name(name: &str) -> String {
    let Some((symbol, rest)) = name.split_once('@') else {
        return name.to_ascii_lowercase();
    };
    let lower = rest.to_ascii_lowercase();
    let canonical = if let Some(suffix) = lower.strip_prefix("optiondepth") {
        format!("depth{suffix}")
    } else {
        match lower.as_str() {
            "optiontrade" => "trade".to_string(),
            "optionsweep" => "sweep".to_string(),
            "optionbookticker" => "bookTicker".to_string(),
            "ticker" => "optionTicker".to_string(),
            _ => rest.to_string(),
        }
    };
    format!("{}@{canonical}", symbol.to_ascii_lowercase())
}

/// Parses `<symbol>@<stream>` against the configured symbol.
pub fn parse_stream(config: &Config, name: &str) -> Result<StreamSpec, ProtocolError> {
    let (symbol, rest) = name
        .split_once('@')
        .ok_or_else(ProtocolError::unknown_stream)?;
    let spec = config
        .symbol(symbol)
        .ok_or_else(ProtocolError::unknown_stream)?;
    let kind = parse_stream_kind_for(config, &spec.symbol, rest)?;
    Ok(StreamSpec {
        // Canonical lowercase symbol, so `EURUSD@bookTicker` and
        // `eurusd@bookTicker` share one registry key.
        key: format!("{}@{}", spec.symbol, rest),
        display: format!("{}@{}", spec.symbol, rest),
        symbol: spec.symbol.clone(),
        kind,
    })
}

/// Parses a stream name for an already-resolved symbol (static or discovered).
pub fn parse_stream_with_symbol(
    config: &Config,
    symbol: &str,
    name: &str,
) -> Result<StreamSpec, ProtocolError> {
    let (given, rest) = name
        .split_once('@')
        .ok_or_else(ProtocolError::unknown_stream)?;
    let kind = parse_stream_kind_for(config, given, rest)?;
    Ok(StreamSpec {
        key: format!("{symbol}@{rest}"),
        display: format!("{symbol}@{rest}"),
        symbol: symbol.to_string(),
        kind,
    })
}

fn parse_stream_kind_for(
    config: &Config,
    symbol: &str,
    rest: &str,
) -> Result<StreamKind, ProtocolError> {
    if rest == "arr" {
        if symbol.eq_ignore_ascii_case("!miniticker") {
            return Ok(StreamKind::AllMiniTicker);
        }
        if symbol.eq_ignore_ascii_case("!ticker") {
            return Ok(StreamKind::AllTicker);
        }
    }
    parse_stream_kind(config, rest)
}

fn parse_stream_kind(config: &Config, rest: &str) -> Result<StreamKind, ProtocolError> {
    match rest {
        "trade" => Ok(StreamKind::Trade),
        "sweep" if config.extensions => Ok(StreamKind::Sweep),
        "bookTicker" => Ok(StreamKind::BookTicker),
        "markPrice" | "markPrice@1s" => Ok(StreamKind::MarkPrice),
        "optionMarkPrice" => Ok(StreamKind::OptionMark),
        "optionMarkPrice@batch" => Ok(StreamKind::OptionMarkBatch),
        "optionTicker" => Ok(StreamKind::OptionTicker),
        rest if rest.starts_with("optionOpenInterest@") => Ok(StreamKind::OptionOpenInterest),
        "arr" => Ok(StreamKind::IndexArray),
        "status" if config.extensions => Ok(StreamKind::Status),
        "lifecycle" if config.lifecycle => Ok(StreamKind::Lifecycle),
        rest if rest.starts_with("kline_") => {
            let interval_ms = parse_kline_interval(&rest["kline_".len()..])
                .ok_or_else(ProtocolError::unknown_stream)?;
            // Only intervals this process actually publishes. Accepting an
            // arbitrary `<ms>ms` key would create unbounded registry churn for
            // a stream that can never carry data.
            if !config.bar_intervals_ms.contains(&interval_ms) {
                return Err(ProtocolError::unknown_stream());
            }
            Ok(StreamKind::Kline { interval_ms })
        }
        rest => parse_depth(rest).ok_or_else(ProtocolError::unknown_stream),
    }
}

fn parse_depth(rest: &str) -> Option<StreamKind> {
    let (head, speed) = rest.rsplit_once('@')?;
    let speed = Speed::parse(speed)?;
    if head == "depth" {
        return Some(StreamKind::DepthDiff(speed));
    }
    let levels = head.strip_prefix("depth")?.parse::<usize>().ok()?;
    if matches!(levels, 5 | 10 | 20) {
        Some(StreamKind::DepthPartial { levels, speed })
    } else {
        None
    }
}

/// Parses a Binance kline interval (`1m`) or an explicit `<ms>ms` value.
pub fn parse_kline_interval(label: &str) -> Option<u64> {
    let millis = match label {
        "1s" => 1_000,
        "1m" => 60_000,
        "3m" => 180_000,
        "5m" => 300_000,
        "15m" => 900_000,
        "30m" => 1_800_000,
        "1h" => 3_600_000,
        "2h" => 7_200_000,
        "4h" => 14_400_000,
        "6h" => 21_600_000,
        "8h" => 28_800_000,
        "12h" => 43_200_000,
        "1d" => 86_400_000,
        "3d" => 259_200_000,
        "1w" => 604_800_000,
        "1M" => 2_592_000_000,
        other => other.strip_suffix("ms")?.parse().ok()?,
    };
    (millis > 0).then_some(millis)
}

/// The Binance label for a millisecond interval.
pub fn kline_label(interval_ms: u64) -> String {
    match interval_ms {
        1_000 => "1s".to_string(),
        60_000 => "1m".to_string(),
        180_000 => "3m".to_string(),
        300_000 => "5m".to_string(),
        900_000 => "15m".to_string(),
        1_800_000 => "30m".to_string(),
        3_600_000 => "1h".to_string(),
        7_200_000 => "2h".to_string(),
        14_400_000 => "4h".to_string(),
        21_600_000 => "6h".to_string(),
        28_800_000 => "8h".to_string(),
        43_200_000 => "12h".to_string(),
        86_400_000 => "1d".to_string(),
        259_200_000 => "3d".to_string(),
        604_800_000 => "1w".to_string(),
        2_592_000_000 => "1M".to_string(),
        other => format!("{other}ms"),
    }
}

/// Binance-compatible request id: a 64-bit signed integer, an alphanumeric
/// string of at most 36 characters, or `null`. The value is echoed unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestId(pub serde_json::Value);

impl<'de> Deserialize<'de> for RequestId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        match &value {
            serde_json::Value::Number(number) if number.as_i64().is_some() => Ok(Self(value)),
            serde_json::Value::String(text)
                if text.len() <= 36 && text.chars().all(|ch| ch.is_ascii_alphanumeric()) =>
            {
                Ok(Self(value))
            }
            serde_json::Value::Null => Ok(Self(value)),
            _ => Err(serde::de::Error::custom(
                "request id must be a 64-bit integer, an alphanumeric string of at most 36 characters, or null",
            )),
        }
    }
}

/// Binance-style control frames.
#[derive(Debug, Deserialize)]
#[serde(tag = "method")]
pub enum ControlMessage {
    #[serde(rename = "SUBSCRIBE")]
    Subscribe { params: Vec<String>, id: RequestId },
    #[serde(rename = "UNSUBSCRIBE")]
    Unsubscribe { params: Vec<String>, id: RequestId },
    #[serde(rename = "LIST_SUBSCRIPTIONS")]
    List { id: RequestId },
}

/// Renders an error reply for a control message.
pub fn control_error(error: &ProtocolError, id: Option<&RequestId>) -> Vec<u8> {
    let mut frame = json!({"code": error.code, "msg": error.message});
    if let Some(id) = id {
        frame["id"] = id.0.clone();
    }
    frame.to_string().into_bytes()
}

/// Renders a successful `null` result.
pub fn control_result(id: &RequestId) -> Vec<u8> {
    json!({"result": null, "id": id.0}).to_string().into_bytes()
}

/// Renders a list-subscription result.
pub fn control_list(id: &RequestId, streams: &[String]) -> Vec<u8> {
    json!({"result": streams, "id": id.0})
        .to_string()
        .into_bytes()
}

fn side_is_maker(fill: &TradeRecord) -> bool {
    fill.taker_side == OrderSide::Sell
}

fn fill_volume(fills: &[TradeRecord]) -> (Fixed, Fixed) {
    let mut volume = Fixed::ZERO;
    let mut quote = Fixed::ZERO;
    for fill in fills {
        volume = volume.saturating_add(fill.volume);
        quote = quote.saturating_add(fill.quote_volume);
    }
    (volume, quote)
}

/// Deterministic public trade id derived from the fill's event position.
///
/// Binance clients treat `t` as a unique trade id, so two fills in the same
/// log entry must not share it. `log_index * 1e9 + ordinal` is stable across
/// replicas and restarts and fits a JSON integer for realistic log positions.
fn trade_id(fill: &TradeRecord) -> u64 {
    fill.log_index
        .saturating_mul(1_000_000_000)
        .saturating_add(u64::from(fill.ordinal))
}

/// One fill on `<symbol>@trade`, with the public Binance spot trade fields.
///
/// Fees, match errors, log indices and order sequences stay internal: they are
/// execution details, not part of a public market-data stream.
pub fn trade_payload(symbol: &SymbolSpec, fill: &TradeRecord) -> Vec<u8> {
    trade_payload_with(symbol, fill, false)
}

/// A trade replayed at subscribe time. It is a normal public trade shape with
/// the additive `snapshot` flag, so a client can seed its tape without folding
/// the same print into a live bar that already came from history.
pub fn trade_snapshot_payload(symbol: &SymbolSpec, fill: &TradeRecord) -> Vec<u8> {
    trade_payload_with(symbol, fill, true)
}

fn trade_payload_with(symbol: &SymbolSpec, fill: &TradeRecord, snapshot: bool) -> Vec<u8> {
    let mut payload = json!({
        "e": "trade",
        "E": fill.ts_ms,
        "s": symbol.symbol,
        "t": trade_id(fill),
        "p": fill.price,
        "q": fill.volume,
        "T": fill.ts_ms,
        "m": side_is_maker(fill),
        "M": true,
    });
    if snapshot {
        payload["snapshot"] = json!(true);
    }
    payload.to_string().into_bytes()
}

/// One taker's fills on `<symbol>@sweep` (engine extension).
pub fn sweep_payload(
    symbol: &SymbolSpec,
    message: &matchengine_raft::market_data::MarketMessage,
) -> Vec<u8> {
    let fills = match &message.body {
        matchengine_raft::market_data::MessageBody::Trade(fills) => fills,
        _ => return Vec::new(),
    };
    let Some(first) = fills.first() else {
        return Vec::new();
    };
    let (volume, quote) = fill_volume(fills);
    let fills_json: Vec<serde_json::Value> = fills
        .iter()
        .map(|fill| {
            json!({
                "t": trade_id(fill),
                "p": fill.price,
                "q": fill.volume,
            })
        })
        .collect();
    json!({
        "e": "sweep",
        "E": message.ts_ms,
        "s": symbol.symbol,
        "u": message.market_seq + 1,
        "T": first.ts_ms,
        "m": side_is_maker(first),
        "fills": fills_json,
        "volume": volume,
        "quoteVolume": quote,
    })
    .to_string()
    .into_bytes()
}

/// Top of book on `<symbol>@bookTicker`, with the public Binance spot fields.
pub fn book_ticker_payload(symbol: &SymbolSpec, bbo: &BboRecord, update_id: u64) -> Vec<u8> {
    json!({
        "u": update_id,
        "s": symbol.symbol,
        "b": bbo.bid,
        "B": bbo.bid_volume,
        "a": bbo.ask,
        "A": bbo.ask_volume,
    })
    .to_string()
    .into_bytes()
}

/// Conflated diff depth on `<symbol>@depth@<speed>`.
pub fn depth_update_payload(
    symbol: &SymbolSpec,
    first_update_id: u64,
    last_update_id: u64,
    bids: &[(Fixed, Fixed)],
    asks: &[(Fixed, Fixed)],
    ts_ms: u64,
) -> Vec<u8> {
    json!({
        "e": "depthUpdate",
        "E": ts_ms,
        "s": symbol.symbol,
        "U": first_update_id,
        "u": last_update_id,
        "b": bids.iter().map(|(price, volume)| [price.to_string(), volume.to_string()]).collect::<Vec<_>>(),
        "a": asks.iter().map(|(price, volume)| [price.to_string(), volume.to_string()]).collect::<Vec<_>>(),
    })
    .to_string()
    .into_bytes()
}

/// Subscribe-time full depth snapshot.
pub fn depth_snapshot_payload(
    symbol: &SymbolSpec,
    last_update_id: u64,
    bids: &[(Fixed, Fixed, u32)],
    asks: &[(Fixed, Fixed, u32)],
    ts_ms: u64,
) -> Vec<u8> {
    json!({
        "e": "depthSnapshot",
        "E": ts_ms,
        "s": symbol.symbol,
        "lastUpdateId": last_update_id,
        "bids": bids.iter().map(|(price, volume, orders)| json!([price.to_string(), volume.to_string(), orders])).collect::<Vec<_>>(),
        "asks": asks.iter().map(|(price, volume, orders)| json!([price.to_string(), volume.to_string(), orders])).collect::<Vec<_>>(),
    })
    .to_string()
    .into_bytes()
}

/// Partial book depth on `<symbol>@depth<levels>@<speed>`.
///
/// Binance's partial-depth payload omits the symbol; we include `s` so a raw
/// `/ws` connection that holds streams for several symbols can attribute each
/// frame without the combined-stream envelope.
pub fn depth_partial_payload(
    symbol: &SymbolSpec,
    last_update_id: u64,
    bids: &[(Fixed, Fixed, u32)],
    asks: &[(Fixed, Fixed, u32)],
) -> Vec<u8> {
    json!({
        "s": symbol.symbol,
        "lastUpdateId": last_update_id,
        "bids": bids.iter().map(|(price, volume, orders)| json!([price.to_string(), volume.to_string(), orders])).collect::<Vec<_>>(),
        "asks": asks.iter().map(|(price, volume, orders)| json!([price.to_string(), volume.to_string(), orders])).collect::<Vec<_>>(),
    })
    .to_string()
    .into_bytes()
}

/// Latest perpetual index/mark observation. The live mark stays off the
/// ledger; this is the public market-data projection.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct MarkPriceView {
    pub epoch: u64,
    pub mark: Fixed,
    pub index: Fixed,
    pub funding_rate: Fixed,
    pub next_funding_ms: u64,
    /// Additive public risk snapshot from the perp ledger.
    pub open_interest: Fixed,
    pub insurance_balance: Fixed,
    pub funding_epoch: u64,
    pub timestamp_ms: u64,
    pub healthy: bool,
    pub reason: String,
    pub sources: Vec<String>,
}

/// Binance `markPriceUpdate` payload.
///
/// `p` is the mark, `i` the index, `P` the estimated settlement price (we
/// publish the mark), `r` the funding rate and `T` the next funding time.
/// `healthy`/`reason`/`sources` are additive diagnostic fields; the engine's
/// public stream otherwise follows the Binance shape.
pub fn mark_price_payload(symbol: &SymbolSpec, view: &MarkPriceView) -> Vec<u8> {
    json!({
        "e": "markPriceUpdate",
        "E": view.timestamp_ms,
        "s": symbol.symbol,
        "p": view.mark,
        "i": view.index,
        // Binance's `P` is the estimated settlement price, not the mark. V1
        // has no settlement-window average, so the index (the settlement
        // reference for a linear perpetual) is the least-wrong public value.
        "P": view.index,
        "r": view.funding_rate,
        "T": view.next_funding_ms,
        "openInterest": view.open_interest,
        "insuranceBalance": view.insurance_balance,
        "fundingEpoch": view.funding_epoch,
        "epoch": view.epoch,
        "healthy": view.healthy,
        "reason": view.reason,
        "sources": view.sources,
    })
    .to_string()
    .into_bytes()
}

/// One options mark observation. The pricer owns the pricing; this struct
/// only carries the public projection to the market-data payload.
#[derive(Clone, Debug)]
pub struct OptionMarkRecord {
    pub contract: u32,
    pub symbol: String,
    pub mark: Fixed,
    pub iv: Fixed,
    pub bid_iv: Option<Fixed>,
    pub ask_iv: Option<Fixed>,
    pub delta: Fixed,
    pub gamma: Fixed,
    pub vega: Fixed,
    pub theta: Fixed,
    pub rho: Fixed,
    pub stress_im_per_contract: Fixed,
    pub stress_mm_per_contract: Fixed,
    /// Latest trade and 24 h rolling volume for the chain snapshot; zero when
    /// the engine feed has no trade yet.
    pub last: Fixed,
    pub volume: Fixed,
}

fn option_mark_fields(
    record: &OptionMarkRecord,
    bbo: Option<&matchengine_raft::market_data::BboRecord>,
) -> serde_json::Map<String, serde_json::Value> {
    let mut map = serde_json::Map::new();
    map.insert("s".to_string(), json!(record.symbol));
    map.insert("contract".to_string(), json!(record.contract));
    map.insert("mp".to_string(), json!(record.mark));
    // Additive alias for clients that call the field `mark`.
    map.insert("mark".to_string(), json!(record.mark));
    map.insert("last".to_string(), json!(record.last));
    map.insert("volume".to_string(), json!(record.volume));
    map.insert("iv".to_string(), json!(record.iv));
    map.insert("bidIv".to_string(), json!(record.bid_iv));
    map.insert("askIv".to_string(), json!(record.ask_iv));
    map.insert("delta".to_string(), json!(record.delta));
    map.insert("gamma".to_string(), json!(record.gamma));
    map.insert("vega".to_string(), json!(record.vega));
    map.insert("theta".to_string(), json!(record.theta));
    map.insert("rho".to_string(), json!(record.rho));
    map.insert(
        "bo".to_string(),
        json!(bbo.map_or(Fixed::ZERO, |bbo| bbo.bid)),
    );
    map.insert(
        "ao".to_string(),
        json!(bbo.map_or(Fixed::ZERO, |bbo| bbo.ask)),
    );
    map.insert(
        "bq".to_string(),
        json!(bbo.map_or(Fixed::ZERO, |bbo| bbo.bid_volume)),
    );
    map.insert(
        "aq".to_string(),
        json!(bbo.map_or(Fixed::ZERO, |bbo| bbo.ask_volume)),
    );
    map.insert("im".to_string(), json!(record.stress_im_per_contract));
    map.insert("mm".to_string(), json!(record.stress_mm_per_contract));
    map
}

/// Binance-style options mark payload. One frame per contract on
/// `<underlying>@optionMarkPrice`; `bo/ao/bq/aq` are merged from the live BBO.
#[allow(clippy::too_many_arguments)]
pub fn option_mark_payload(
    underlying: &str,
    index: Fixed,
    record: &OptionMarkRecord,
    bbo: Option<&matchengine_raft::market_data::BboRecord>,
    epoch: u64,
    ts_ms: u64,
    healthy: bool,
    reason: &str,
) -> Vec<u8> {
    let mut map = option_mark_fields(record, bbo);
    map.insert("e".to_string(), json!("optionMarkPrice"));
    map.insert("E".to_string(), json!(ts_ms));
    map.insert("i".to_string(), json!(index));
    map.insert("u".to_string(), json!(underlying));
    map.insert("epoch".to_string(), json!(epoch));
    map.insert("h".to_string(), json!(healthy));
    map.insert("reason".to_string(), json!(reason));
    serde_json::Value::Object(map).to_string().into_bytes()
}

/// Batched options mark payload for `<underlying>@optionMarkPrice@batch`. One
/// frame per pricer tick carries every contract mark, avoiding a frame burst
/// proportional to the chain width while the singular stream remains
/// compatible for Binance-style/legacy clients.
#[allow(clippy::too_many_arguments)]
pub fn option_mark_batch_payload(
    underlying: &str,
    index: Fixed,
    records: &[(
        OptionMarkRecord,
        Option<matchengine_raft::market_data::BboRecord>,
    )],
    epoch: u64,
    ts_ms: u64,
    healthy: bool,
    reason: &str,
) -> Vec<u8> {
    let marks: Vec<serde_json::Value> = records
        .iter()
        .map(|(record, bbo)| serde_json::Value::Object(option_mark_fields(record, bbo.as_ref())))
        .collect();
    json!({
        "e": "optionMarkPriceBatch",
        "E": ts_ms,
        "i": index,
        "u": underlying,
        "epoch": epoch,
        "h": healthy,
        "reason": reason,
        "marks": marks,
    })
    .to_string()
    .into_bytes()
}

/// Binance options open-interest frame.
pub fn option_open_interest_payload(
    symbol: &str,
    expiration: &str,
    sum_open_interest: Fixed,
    sum_open_interest_usd: Fixed,
    ts_ms: u64,
) -> Vec<u8> {
    json!({
        "e": "optionOpenInterest",
        "E": ts_ms,
        "s": symbol,
        "expiration": expiration,
        "sumOpenInterest": sum_open_interest,
        "sumOpenInterestUsd": sum_open_interest_usd,
    })
    .to_string()
    .into_bytes()
}

/// One 24-hour rolling trade window for the options ticker.
#[derive(Clone, Copy, Debug, Default)]
pub struct RollingTradeStats {
    pub window_start_ms: u64,
    pub open: Fixed,
    pub high: Fixed,
    pub low: Fixed,
    pub last: Fixed,
    pub volume: Fixed,
    pub quote_volume: Fixed,
    pub trades: u64,
}

impl RollingTradeStats {
    pub fn record(&mut self, trade: &matchengine_raft::market_data::TradeRecord) {
        const DAY_MS: u64 = 86_400_000;
        if self.window_start_ms == 0 || trade.ts_ms.saturating_sub(self.window_start_ms) >= DAY_MS {
            *self = Self {
                window_start_ms: trade.ts_ms,
                open: trade.price,
                high: trade.price,
                low: trade.price,
                last: trade.price,
                volume: trade.volume,
                quote_volume: trade.quote_volume,
                trades: 1,
            };
            return;
        }
        self.high = self.high.max(trade.price);
        self.low = if self.low <= Fixed::ZERO {
            trade.price
        } else {
            self.low.min(trade.price)
        };
        self.last = trade.price;
        self.volume += trade.volume;
        self.quote_volume += trade.quote_volume;
        self.trades = self.trades.saturating_add(1);
    }
}

/// Binance options ticker over the current 24 h rolling trade window.
pub fn option_ticker_payload(
    symbol: &SymbolSpec,
    stats: &RollingTradeStats,
    bbo: Option<&matchengine_raft::market_data::BboRecord>,
    ts_ms: u64,
) -> Vec<u8> {
    json!({
        "e": "optionTicker",
        "E": ts_ms,
        "s": symbol.symbol,
        "b": bbo.map_or(Fixed::ZERO, |bbo| bbo.bid),
        "B": bbo.map_or(Fixed::ZERO, |bbo| bbo.bid_volume),
        "a": bbo.map_or(Fixed::ZERO, |bbo| bbo.ask),
        "A": bbo.map_or(Fixed::ZERO, |bbo| bbo.ask_volume),
        "o": stats.open,
        "h": stats.high,
        "l": stats.low,
        "c": stats.last,
        "v": stats.volume,
        "q": stats.quote_volume,
        "n": stats.trades,
        "w": stats.window_start_ms,
    })
    .to_string()
    .into_bytes()
}

/// Binance `!optionSymbol` contract lifecycle event.
pub fn option_symbol_payload(symbol: &str, phase: &str, ts_ms: u64) -> Vec<u8> {
    json!({
        "e": "optionSymbol",
        "E": ts_ms,
        "s": symbol,
        "ps": phase.to_ascii_uppercase(),
        "t": ts_ms,
    })
    .to_string()
    .into_bytes()
}

/// Binance `!index@arr` options underlying index update.
pub fn option_index_payload(underlying: &str, price: Fixed, ts_ms: u64) -> Vec<u8> {
    json!([{
        "e": "indexPriceUpdate",
        "E": ts_ms,
        "s": underlying,
        "i": underlying,
        "p": price,
    }])
    .to_string()
    .into_bytes()
}

/// One row for the all-market `!miniTicker@arr` stream. Binance pushes the
/// array once per interval; this shape matches `24hrMiniTicker` without the
/// per-symbol bid/ask (use `!ticker@arr` for those).
pub fn all_market_mini_ticker_row(
    symbol: &SymbolSpec,
    stats: &RollingTradeStats,
    ts_ms: u64,
) -> serde_json::Value {
    json!({
        "e": "24hrMiniTicker",
        "E": ts_ms,
        "s": symbol.symbol,
        "c": stats.last,
        "o": stats.open,
        "h": stats.high,
        "l": stats.low,
        "v": stats.volume,
        "q": stats.quote_volume,
    })
}

/// One row for the all-market `!ticker@arr` stream (`24hrTicker` shape with
/// the latest BBO and rolling 24 h trade statistics).
pub fn all_market_ticker_row(
    symbol: &SymbolSpec,
    stats: &RollingTradeStats,
    bbo: Option<&matchengine_raft::market_data::BboRecord>,
    ts_ms: u64,
) -> serde_json::Value {
    let change = stats.last - stats.open;
    let change_percent = if stats.open > Fixed::ZERO {
        (change * Fixed::from_units(100)) / stats.open
    } else {
        Fixed::ZERO
    };
    let weighted_avg = if stats.volume > Fixed::ZERO {
        stats.quote_volume / stats.volume
    } else {
        Fixed::ZERO
    };
    json!({
        "e": "24hrTicker",
        "E": ts_ms,
        "s": symbol.symbol,
        "p": change,
        "P": change_percent,
        "w": weighted_avg,
        "x": stats.open,
        "c": stats.last,
        "b": bbo.map_or(Fixed::ZERO, |bbo| bbo.bid),
        "B": bbo.map_or(Fixed::ZERO, |bbo| bbo.bid_volume),
        "a": bbo.map_or(Fixed::ZERO, |bbo| bbo.ask),
        "A": bbo.map_or(Fixed::ZERO, |bbo| bbo.ask_volume),
        "o": stats.open,
        "h": stats.high,
        "l": stats.low,
        "v": stats.volume,
        "q": stats.quote_volume,
        "O": stats.window_start_ms,
        "C": ts_ms,
        "n": stats.trades,
    })
}

/// One OHLCV bar on `<symbol>@kline_<interval>`.
pub fn kline_payload(
    symbol: &SymbolSpec,
    bar: &BarRecord,
    quote_volume: Fixed,
    ts_ms: u64,
    closed: bool,
    seq: u64,
    rev: u32,
) -> Vec<u8> {
    json!({
        "e": "kline",
        "E": ts_ms,
        "s": symbol.symbol,
        "k": {
            "t": bar.window_start_ms,
            "T": bar.window_start_ms.saturating_add(bar.interval_ms).saturating_sub(1),
            "s": symbol.symbol,
            "i": kline_label(bar.interval_ms),
            "o": bar.open,
            "c": bar.close,
            "h": bar.high,
            "l": bar.low,
            "v": bar.volume,
            "n": bar.trade_count,
            "x": closed,
            "q": quote_volume,
            // Additive provenance: the engine `market_seq` that last changed
            // the bar and the history revision. Binance clients ignore unknown
            // fields; the native repair path uses them to detect missed frames.
            "seq": seq,
            "rev": rev,
        }
    })
    .to_string()
    .into_bytes()
}

/// Diagnostic status on `<symbol>@status`.
pub fn status_payload(
    symbol: &SymbolSpec,
    status: &StatusRecord,
    last_update_id: u64,
    epoch: u64,
    leader_id: u64,
    ready: bool,
    ts_ms: u64,
) -> Vec<u8> {
    json!({
        "e": "status",
        "E": ts_ms,
        "s": symbol.symbol,
        "lastUpdateId": last_update_id,
        "lastLogIndex": status.last_log_index,
        "lastOrdinal": status.last_ordinal,
        "bookSequence": status.book_sequence,
        "pendingStops": status.pending_stops,
        "epoch": epoch,
        "leaderId": leader_id,
        "ready": ready,
    })
    .to_string()
    .into_bytes()
}

/// Order-lifecycle records on `<symbol>@lifecycle` (engine extension).
///
/// The public feed keeps the visible lifecycle (kind, side, price, volume and
/// reason) but drops fee, match-error and log-position fields, which belong to
/// private execution data rather than a public market-data stream.
pub fn lifecycle_payload(symbol: &SymbolSpec, records: &[LifecycleRecord], ts_ms: u64) -> Vec<u8> {
    let events: Vec<serde_json::Value> = records
        .iter()
        .map(|record| {
            let mut value = serde_json::to_value(record).expect("lifecycle record serializes");
            if let Some(object) = value.as_object_mut() {
                for key in [
                    "log_index",
                    "ordinal",
                    "taker_fee",
                    "taker_fee_asset",
                    "maker_fee",
                    "maker_fee_asset",
                    "error",
                ] {
                    object.remove(key);
                }
            }
            value
        })
        .collect();
    json!({
        "e": "lifecycle",
        "E": ts_ms,
        "s": symbol.symbol,
        "events": events,
    })
    .to_string()
    .into_bytes()
}

/// A resync notice sent when depth state can no longer be trusted.
pub fn resync_payload(symbol: &SymbolSpec, reason: &str, dropped: u32) -> Vec<u8> {
    json!({
        "e": "resync",
        "s": symbol.symbol,
        "reason": reason,
        "dropped": dropped,
    })
    .to_string()
    .into_bytes()
}

/// Convenience for tests: parses a payload back into JSON.
pub fn as_json(bytes: &[u8]) -> serde_json::Value {
    serde_json::from_slice(bytes).expect("valid JSON payload")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        Config::for_test("127.0.0.1:0")
    }

    #[test]
    fn kline_payload_keeps_the_reference_shape_and_adds_provenance() {
        let spec = SymbolSpec {
            symbol: "eurusd".to_string(),
            symbol_id: 0,
            base_asset: "EUR".to_string(),
            quote_asset: "USD".to_string(),
        };
        let bar = matchengine_raft::market_data::BarRecord {
            interval_ms: 60_000,
            window_start_ms: 1_735_689_600_000,
            last_ts_ms: 1_735_689_600_500,
            open: "1.000000000000000001".parse().unwrap(),
            high: "1.100000000000000002".parse().unwrap(),
            low: "0.900000000000000003".parse().unwrap(),
            close: "1.050000000000000004".parse().unwrap(),
            volume: "2.000000000000000005".parse().unwrap(),
            trade_count: 3,
            bar_seq: 42,
        };
        let value = as_json(&kline_payload(
            &spec,
            &bar,
            "3.000000000000000006".parse().unwrap(),
            1_735_689_600_500,
            false,
            884_431,
            2,
        ));
        assert_eq!("kline", value["e"]);
        for field in ["t", "T", "s", "i", "o", "c", "h", "l", "v", "n", "x", "q"] {
            assert!(!value["k"][field].is_null(), "missing k.{field}");
        }
        assert_eq!("1m", value["k"]["i"]);
        assert_eq!(884_431, value["k"]["seq"]);
        assert_eq!(2, value["k"]["rev"]);
    }

    #[test]
    fn parses_the_stream_catalogue() {
        let config = config();
        for (name, kind) in [
            ("eurusd@trade", StreamKind::Trade),
            ("eurusd@sweep", StreamKind::Sweep),
            ("eurusd@bookTicker", StreamKind::BookTicker),
            ("eurusd@status", StreamKind::Status),
            ("eurusd@lifecycle", StreamKind::Lifecycle),
            ("eurusd@depth@100ms", StreamKind::DepthDiff(Speed::Ms100)),
            ("eurusd@depth@1000ms", StreamKind::DepthDiff(Speed::Ms1000)),
            (
                "eurusd@depth5@100ms",
                StreamKind::DepthPartial {
                    levels: 5,
                    speed: Speed::Ms100,
                },
            ),
            (
                "eurusd@depth20@1000ms",
                StreamKind::DepthPartial {
                    levels: 20,
                    speed: Speed::Ms1000,
                },
            ),
            (
                "eurusd@kline_1m",
                StreamKind::Kline {
                    interval_ms: 60_000,
                },
            ),
        ] {
            assert_eq!(kind, parse_stream(&config, name).unwrap().kind, "{name}");
        }
        assert_eq!(
            "eurusd@bookTicker",
            parse_stream(&config, "EURUSD@bookTicker").unwrap().key
        );
        assert!(parse_stream(&config, "btcusdt@trade").is_err());
        assert!(parse_stream(&config, "eurusd@depth7@100ms").is_err());
        assert!(parse_stream(&config, "eurusd@depth@250ms").is_err());
        assert!(parse_stream(&config, "eurusd@kline_2m").is_err());
        assert!(parse_stream(&config, "eurusd").is_err());
    }

    #[test]
    fn options_stream_names_normalize_to_the_engine_names() {
        let config = config();
        for (alias, canonical) in [
            ("EURUSD@optionTrade", "eurusd@trade"),
            ("eurusd@optionBookTicker", "eurusd@bookTicker"),
            ("eurusd@optionDepth@100ms", "eurusd@depth@100ms"),
            ("eurusd@optionDepth5@1000ms", "eurusd@depth5@1000ms"),
        ] {
            let normalized = normalize_stream_name(alias);
            assert_eq!(canonical, normalized, "{alias}");
            assert_eq!(
                parse_stream(&config, canonical).unwrap().kind,
                parse_stream(&config, &normalized).unwrap().kind,
                "{alias}"
            );
        }
        assert_eq!("eurusd@trade", normalize_stream_name("EURUSD@trade"));
        assert_eq!("optiontrade", normalize_stream_name("optionTrade"));
    }

    #[test]
    fn parses_options_mark_and_index_streams() {
        let config = config();
        let mark = parse_stream_with_symbol(&config, "qqq", "qqq@optionMarkPrice").unwrap();
        assert_eq!(StreamKind::OptionMark, mark.kind);
        assert_eq!("qqq@optionMarkPrice", mark.key);
        assert!(!mark.is_latest_value());
        let batch = parse_stream_with_symbol(&config, "qqq", "qqq@optionMarkPrice@batch").unwrap();
        assert_eq!(StreamKind::OptionMarkBatch, batch.kind);
        assert_eq!("qqq@optionMarkPrice@batch", batch.key);
        assert!(!batch.is_latest_value());
        let index = parse_stream_with_symbol(&config, "!index", "!index@arr").unwrap();
        assert_eq!(StreamKind::IndexArray, index.kind);
        assert_eq!("!index@arr", index.key);
        assert_eq!(
            StreamKind::OptionTicker,
            parse_stream_with_symbol(&config, "eurusd", "eurusd@optionTicker")
                .unwrap()
                .kind
        );
        assert_eq!(
            "eurusd@optionTicker",
            normalize_stream_name("EURUSD@ticker")
        );
        let oi = parse_stream_with_symbol(&config, "qqq", "qqq@optionOpenInterest@261211").unwrap();
        assert_eq!(StreamKind::OptionOpenInterest, oi.kind);
        assert_eq!("qqq@optionOpenInterest@261211", oi.key);
        assert!(!oi.is_latest_value());
        let symbol_event: serde_json::Value =
            serde_json::from_slice(&option_symbol_payload("qqq-261211-630-c", "trading", 1_000))
                .unwrap();
        assert_eq!("optionSymbol", symbol_event["e"]);
        assert_eq!("TRADING", symbol_event["ps"]);
        assert_eq!(
            serde_json::json!([{
                "e": "indexPriceUpdate",
                "E": 1_000,
                "s": "QQQ",
                "i": "QQQ",
                "p": "630",
            }]),
            serde_json::from_slice::<serde_json::Value>(&option_index_payload(
                "QQQ",
                Fixed::from_units(630),
                1_000
            ))
            .unwrap()
        );
    }

    #[test]
    fn lifecycle_can_be_disabled() {
        let mut config = config();
        config.lifecycle = false;
        assert!(parse_stream(&config, "eurusd@lifecycle").is_err());
    }

    #[test]
    fn public_catalogue_excludes_extensions() {
        let mut config = config();
        config.extensions = false;
        config.lifecycle = false;
        assert!(parse_stream(&config, "eurusd@trade").is_ok());
        assert!(parse_stream(&config, "eurusd@bookTicker").is_ok());
        assert!(parse_stream(&config, "eurusd@sweep").is_err());
        assert!(parse_stream(&config, "eurusd@status").is_err());
        assert!(parse_stream(&config, "eurusd@lifecycle").is_err());
    }

    #[test]
    fn kline_labels_round_trip() {
        for label in [
            "1s", "1m", "3m", "5m", "15m", "30m", "1h", "2h", "4h", "6h", "8h", "12h", "1d", "3d",
            "1w", "1M",
        ] {
            let millis = parse_kline_interval(label).unwrap();
            assert_eq!(label, kline_label(millis), "{label}");
        }
        assert_eq!(Some(2_500), parse_kline_interval("2500ms"));
        assert_eq!("2500ms", kline_label(2_500));
    }

    #[test]
    fn kline_intervals_reject_zero_malformed_and_overflowing_values() {
        for label in [
            "0ms",
            "ms",
            "-1ms",
            "1.5m",
            "nope",
            "18446744073709551616ms",
        ] {
            assert_eq!(None, parse_kline_interval(label), "{label}");
        }
    }

    #[test]
    fn depth_payloads_use_absolute_levels() {
        let config = config();
        let symbol = &config.symbols[0];
        let payload = depth_update_payload(
            symbol,
            3,
            4,
            &[(Fixed::from_units(100), Fixed::from_units(7))],
            &[],
            1_000,
        );
        let value = as_json(&payload);
        assert_eq!("depthUpdate", value["e"]);
        assert_eq!(3, value["U"]);
        assert_eq!(4, value["u"]);
        assert_eq!("100", value["b"][0][0]);
        assert_eq!("7", value["b"][0][1]);

        let snapshot = depth_snapshot_payload(
            symbol,
            2,
            &[(Fixed::from_units(100), Fixed::from_units(7), 2)],
            &[],
            1_000,
        );
        let value = as_json(&snapshot);
        assert_eq!(2, value["lastUpdateId"]);
        assert_eq!(2, value["bids"][0][2]);
    }

    #[test]
    fn control_replies_echo_the_id() {
        assert_eq!(
            br#"{"id":7,"result":null}"#.to_vec(),
            control_result(&RequestId(serde_json::json!(7)))
        );
        let value = as_json(&control_error(
            &ProtocolError {
                code: 0,
                message: "unknown stream".to_string(),
            },
            Some(&RequestId(serde_json::json!(9))),
        ));
        assert_eq!(0, value["code"]);
        assert_eq!("unknown stream", value["msg"]);
        assert_eq!(9, value["id"]);
    }

    #[test]
    fn request_ids_accept_numbers_strings_and_null() {
        let numeric: ControlMessage =
            serde_json::from_str(r#"{"method":"LIST_SUBSCRIPTIONS","id":7}"#).unwrap();
        let textual: ControlMessage =
            serde_json::from_str(r#"{"method":"LIST_SUBSCRIPTIONS","id":"abc123"}"#).unwrap();
        let null: ControlMessage =
            serde_json::from_str(r#"{"method":"LIST_SUBSCRIPTIONS","id":null}"#).unwrap();
        match numeric {
            ControlMessage::List { id } => assert_eq!(id.0, serde_json::json!(7)),
            _ => panic!("wrong variant"),
        }
        match textual {
            ControlMessage::List { id } => assert_eq!(id.0, serde_json::json!("abc123")),
            _ => panic!("wrong variant"),
        }
        match null {
            ControlMessage::List { id } => assert_eq!(id.0, serde_json::Value::Null),
            _ => panic!("wrong variant"),
        }
        assert!(
            serde_json::from_str::<ControlMessage>(
                r#"{"method":"LIST_SUBSCRIPTIONS","id":"has spaces"}"#
            )
            .is_err()
        );
    }
}
