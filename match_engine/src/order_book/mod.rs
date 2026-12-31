use serde::ser::SerializeSeq;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashSet;
use std::collections::btree_map::OccupiedEntry;

mod book;
#[cfg(test)]
mod conformance_tests;
pub mod fixed;
mod indexes;
mod maintenance;
#[cfg(test)]
mod property_tests;
mod validation;

pub use fixed::AssetClass;
pub use fixed::AssetId;
pub use fixed::FeeAsset;
pub use fixed::FeeAssetPolicy;
pub use fixed::Fixed;
pub use fixed::MAX_FEE_RATE;
pub use fixed::MIN_FEE_RATE;
pub use fixed::StpMode;
pub use fixed::SymbolConfig;
pub use fixed::VolumeUnit;
use indexes::ExpiryIndex;
use indexes::StopIndex;

/// Specifies whether an order is a buy (bid) or sell (ask) order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderSide {
    /// Buy order - trader wants to purchase an asset.
    Buy,
    /// Sell order - trader wants to sell an asset.
    Sell,
}

/// Specifies the type of operation to perform on an order.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum OrderCmd {
    /// Place a new order in the order book.
    Place,
    /// Cancel an existing order from the order book.
    Cancel,
}

/// Specifies the type of order (execution style).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderType {
    /// Market order - executes immediately at the best available price,
    /// ignoring its own `price`. Whatever it cannot execute is cancelled, so a
    /// market order never rests.
    Market,
    /// Limit order - executes only at the specified price or better.
    Limit,
}

/// How a pegged order derives its resting price.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PegReference {
    /// Own-side best non-pegged quote: a buy joins the best bid, a sell the
    /// best ask.
    Primary,
    /// Midpoint of the non-pegged best bid and best ask.
    Midpoint,
    /// Most recent trade price.
    LastTrade,
}

/// How long an order stays live: the classic time-in-force policies.
///
/// Variants and semantics mirror `pricelevel::TimeInForce` from
/// [OrderBook-rs](https://github.com/joaquinbejar/OrderBook-rs): `Ioc` and
/// `Fok` are immediate (whatever does not execute is cancelled, never
/// rested), `Gtd` carries its expiry as a Unix timestamp in milliseconds, and
/// `Day` expires at the trading-day close when the caller supplies one.
///
/// Expiry is never evaluated against a wall clock inside the state machine:
/// every mutating request carries the leader's intake timestamp through the
/// log and purges due GTD orders before applying, while `Day` waits for an
/// explicit [`crate::store::MatchEngineRequest::PurgeExpired`] with the trading
/// day's close. Every replica evicts exactly the same orders.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum TimeInForce {
    /// Good-'til-cancelled: rests until it fills or is cancelled (the default).
    #[default]
    #[serde(alias = "gtc")]
    Gtc,
    /// Immediate-or-cancel: execute what crosses now, cancel the remainder.
    #[serde(alias = "ioc")]
    Ioc,
    /// Fill-or-kill: execute everything now or cancel the whole order.
    #[serde(alias = "fok")]
    Fok,
    /// Good-'til-date: rests until `expiry` (Unix timestamp in milliseconds).
    #[serde(alias = "gtd")]
    Gtd(u64),
    /// Good for the day: rests until the trading-day close supplied with the
    /// expiry purge. Without a close it behaves like GTC.
    #[serde(alias = "day")]
    Day,
}

impl TimeInForce {
    /// `true` when the unfilled part of such an order is cancelled after the
    /// sweep instead of resting (IOC and FOK).
    pub fn is_immediate(&self) -> bool {
        matches!(self, Self::Ioc | Self::Fok)
    }

    /// `true` when the order can be removed by an expiry purge.
    pub fn has_expiry(&self) -> bool {
        matches!(self, Self::Gtd(_) | Self::Day)
    }

    /// Whether an order with this time in force has expired at `now_ms`.
    ///
    /// `Gtd` expires at or after its deadline. `Day` expires at the close, but
    /// only when the caller supplies one; `day_close_ms: None` keeps Day
    /// orders live (the same rule `pricelevel` uses).
    pub fn is_expired(&self, now_ms: u64, day_close_ms: Option<u64>) -> bool {
        match self {
            Self::Gtd(expiry) => now_ms >= *expiry,
            Self::Day => day_close_ms.is_some_and(|close| now_ms >= close),
            _ => false,
        }
    }
}

/// Why the engine refused an order outright: it never entered the book and
/// nothing executed for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectReason {
    /// Fill-or-kill: the book could not fill the whole order at its price.
    FokUnfillable,
    /// Post-only: the order would have crossed the book, so it was refused
    /// instead of taking liquidity.
    PostOnlyWouldCross,
    /// Stop order: the last trade price already crossed the stop price, and a
    /// stop never turns into an order on entry (it only triggers on new
    /// trades).
    StopWouldTrigger,
    /// Good-'til-date: the expiry is not after the order's own timestamp.
    GtdAlreadyExpired,
    /// Cancel or amend: no resting order matches the supplied key.
    OrderNotFound,
    /// Amend: the order cannot be amended (a stop or a market order, which do
    /// not rest on the book).
    UnsupportedOrder,
    /// Amend: the new price would cross the opposite side. A resting book must
    /// never cross; cancel and place a new order to take liquidity.
    AmendWouldCross,
    /// Self-trade prevention cancelled a maker or the taker remainder.
    SelfTradePrevented,
    /// A pegged order's target would cross the opposite non-pegged touch.
    PegWouldCross,
    /// A peg has no non-pegged BBO or last trade to reference.
    PegReferenceUnavailable,
    /// Volume, price or an unsupported type combination is out of range.
    InvalidOrder,
}

/// Represents a single order in the order book.
///
/// An order contains all necessary information about a trader's request
/// to buy or sell an asset, including price, volume, and timing information
/// for matching and prioritization.
///
/// The plain fields (side/price/volume plus [`OrderType`]) are the core
/// order; the optional fields layer the additional types on top of the same
/// structure, mirroring how OrderBook-rs layers time in force, post-only,
/// icebergs and stops over one order record. Every new field has a serde
/// default, so payloads written before they existed still deserialize.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Order {
    /// The type of order (Limit or Market).
    pub live: OrderType,
    /// Whether this is a Buy or Sell order.
    pub side: OrderSide,
    /// Instrument id. It must match this process/cluster's configured
    /// [`crate::order_book::fixed::SymbolConfig`], which controls accepted
    /// price and quantity precision; values are stored at the common 18-decimal
    /// scale. Multi-symbol means a separate process/cluster per symbol.
    #[serde(default)]
    pub symbol_id: u32,
    /// The price level for this order (for limit orders), scale 18.
    pub price: Fixed,
    /// The quantity of the asset to trade.
    ///
    /// For a resting iceberg order this is the currently displayed tranche;
    /// [`Order::open_volume`] reports the tranche plus the hidden reserve.
    pub volume: Fixed,

    /// Gross size unit. `Base` means `volume` is a base quantity; `Quote`
    /// means it is a quote amount. Quote limit orders are normalized to base
    /// before resting; quote market orders use quote-budget matching.
    #[serde(default)]
    pub volume_unit: VolumeUnit,
    /// The client's gross amount in `requested_volume_unit`, retained for
    /// audit when a quote limit order is normalized to base. Zero means the
    /// original amount was `volume`.
    #[serde(default)]
    pub requested_volume: Fixed,
    /// The unit of `requested_volume`.
    #[serde(default)]
    pub requested_volume_unit: VolumeUnit,
    /// Maker fee rate as a signed fraction of notional, set from the user
    /// level at placement (`"0.001"` = 10 bps; negative = rebate).
    #[serde(default)]
    pub maker_fee_rate: Fixed,
    /// Taker fee rate as a signed fraction of notional, set from the user
    /// level at placement (`"0.001"` = 10 bps; negative = rebate).
    #[serde(default)]
    pub taker_fee_rate: Fixed,
    /// Trader identity used by self-trade prevention. `None` means the order
    /// has no identity and never matches another anonymous order for STP.
    #[serde(default)]
    pub owner_id: Option<u64>,

    /// Unique identifier for the order.
    pub id: u64,
    /// Sequence number for ordering orders at the same price level.
    ///
    /// This ensures price-time priority - orders with lower sequence
    /// numbers are matched first at the same price level. Optional on input:
    /// `apply` assigns the real sequence and clients may omit it.
    #[serde(default)]
    pub sequence: u64,

    /// Time in force ([`TimeInForce`]); defaults to GTC.
    #[serde(default)]
    pub tif: TimeInForce,
    /// Post-only: never take liquidity. If the order would cross the book it
    /// is refused outright ([`RejectReason::PostOnlyWouldCross`]) instead of
    /// trading; otherwise it rests in full like a GTC limit.
    #[serde(default)]
    pub post_only: bool,
    /// Market-to-limit: sweep like a market order, then rest any remainder at
    /// the last fill price as an ordinary limit order. Cleared when the
    /// remainder rests; no fill cancels the whole order.
    #[serde(default)]
    pub market_to_limit: bool,
    /// Positive trailing distance for a trailing stop; zero means this is not a
    /// trailing stop. The derived trigger is stored in `stop_price`.
    #[serde(default)]
    pub trail_offset: Fixed,
    /// Engine-managed high/low-water reference for a trailing stop. A client
    /// value is overwritten at placement; `0` means not initialised yet.
    #[serde(default)]
    pub trail_reference: Fixed,
    /// Peg target for a resting limit order; `None` means a normal order.
    #[serde(default)]
    pub peg: Option<PegReference>,
    /// Signed offset applied to the peg target.
    #[serde(default)]
    pub peg_offset: Fixed,
    /// Stop (trigger) price; `0.0` means the order is not a stop. When set,
    /// the order parks off the book until the last trade price elects it
    /// (sell: a trade at or below the stop; buy: a trade at or above it), then
    /// executes immediately as this order's `live` type — `Limit` makes it a
    /// stop-limit, `Market` a stop-market. The child never rests: whatever it
    /// cannot execute is cancelled.
    ///
    /// Prices are positive, so `0.0` doubles as "none" and keeps [`Order`]
    /// small enough to stay cheap to copy on the matching path.
    #[serde(default)]
    pub stop_price: Fixed,
    /// Iceberg display size (`0.0` means the order is not an iceberg): the
    /// visible tranche of a resting iceberg order. Whatever the sweep leaves
    /// over rests in [`Order::hidden_volume`], out of sight of depth and
    /// matching, and is drawn back into `volume` one tranche at a time as the
    /// visible part is consumed.
    #[serde(default)]
    pub display_volume: Fixed,
    /// Hidden reserve of a resting iceberg order. Invisible to depth and
    /// matching until the visible tranche is consumed.
    #[serde(default)]
    pub hidden_volume: Fixed,
    /// Intake timestamp (Unix ms), stamped by the receiving leader before the
    /// order is proposed (client values are overwritten). It is recorded in the
    /// log, validates GTD expiries, triggers the automatic GTD purge for every
    /// mutating request, and labels every market-data record derived from the
    /// order; `apply` itself never reads a clock.
    #[serde(default)]
    pub timestamp: u64,
}

impl Order {
    /// Creates a new GTC limit order with the specified parameters.
    ///
    /// # Arguments
    ///
    /// * `side` - Whether this is a Buy or Sell order
    /// * `price` - The price level for the limit order
    /// * `size` - The quantity to trade
    /// * `sequence` - Sequence number for price-time priority
    ///
    /// # Returns
    ///
    /// A new Order instance with `OrderType::Limit` and `TimeInForce::Gtc`.
    /// The identifier stays 0: never rebuild a resting order with this.
    pub fn new(
        side: OrderSide,
        price: impl Into<Fixed>,
        size: impl Into<Fixed>,
        sequence: u64,
    ) -> Self {
        Self {
            live: OrderType::Limit,
            side,
            symbol_id: 0,
            price: price.into(),
            volume: size.into(),
            volume_unit: VolumeUnit::Base,
            requested_volume: Fixed::ZERO,
            requested_volume_unit: VolumeUnit::Base,
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            owner_id: None,
            id: 0,
            sequence,
            tif: TimeInForce::Gtc,
            post_only: false,
            market_to_limit: false,
            trail_offset: Fixed::ZERO,
            trail_reference: Fixed::ZERO,
            peg: None,
            peg_offset: Fixed::ZERO,
            stop_price: Fixed::ZERO,
            display_volume: Fixed::ZERO,
            hidden_volume: Fixed::ZERO,
            timestamp: 0,
        }
    }

    /// Sets the instrument id without changing any other field.
    pub fn with_symbol(mut self, symbol_id: u32) -> Self {
        self.symbol_id = symbol_id;
        self
    }

    /// Sets the maker and taker fee rates, both fractions of notional.
    pub fn with_fee_rates(mut self, maker: impl Into<Fixed>, taker: impl Into<Fixed>) -> Self {
        self.maker_fee_rate = maker.into();
        self.taker_fee_rate = taker.into();
        self
    }

    /// Sets the client volume unit; `volume` remains the gross amount in it.
    pub fn with_volume_unit(mut self, unit: VolumeUnit) -> Self {
        self.volume_unit = unit;
        self
    }

    /// Total open volume: the visible part plus any iceberg reserve.
    ///
    /// This is what a cancel or expiry of this order removes, and what a FOK
    /// preflight may draw on.
    pub fn open_volume(&self) -> Fixed {
        self.volume + self.hidden_volume
    }

    /// `true` when the order is parked off the book until its stop price
    /// triggers. This includes fixed stops and trailing stops.
    pub fn is_stop(&self) -> bool {
        self.stop_price > Fixed::ZERO || self.trail_offset > Fixed::ZERO
    }

    /// `true` for a trailing stop (`trail_offset > 0`).
    pub fn is_trailing_stop(&self) -> bool {
        self.trail_offset > Fixed::ZERO
    }

    /// `true` for a pegged resting limit order.
    pub fn is_pegged(&self) -> bool {
        self.peg.is_some()
    }

    /// `true` for a market order whose remainder rests at the last fill price.
    pub fn is_market_to_limit(&self) -> bool {
        self.market_to_limit
    }

    /// Whether a trade at `last_trade_price` elects this stop order: a sell
    /// stop fires at or below its stop price, a buy stop at or above it.
    fn stop_elected(&self, last_trade_price: Fixed) -> bool {
        let trigger = if self.is_trailing_stop() {
            if self.trail_reference <= Fixed::ZERO {
                return false;
            }
            self.trailing_trigger().unwrap_or(Fixed::ZERO)
        } else {
            self.stop_price
        };
        match self.side {
            OrderSide::Buy => last_trade_price >= trigger,
            OrderSide::Sell => last_trade_price <= trigger,
        }
    }

    /// The current trailing trigger, if the reference has been initialised.
    fn trailing_trigger(&self) -> Option<Fixed> {
        if !self.is_trailing_stop() || self.trail_reference <= Fixed::ZERO {
            return None;
        }
        Some(match self.side {
            OrderSide::Buy => self.trail_reference + self.trail_offset,
            OrderSide::Sell => self.trail_reference - self.trail_offset,
        })
    }
}

/// Equality for orders compares the identifying fields and the current size.
///
/// `id`, `side`, `symbol_id` and `sequence` distinguish two orders even when
/// their price and volume happen to match; the price and volume are included
/// so a partial fill or amendment is observable.
impl PartialEq for Order {
    fn eq(&self, other: &Self) -> bool {
        (self.id == other.id)
            && (self.side == other.side)
            && (self.symbol_id == other.symbol_id)
            && (self.sequence == other.sequence)
            && (self.price == other.price)
            && (self.volume == other.volume)
    }
}

impl Eq for Order {}

/// Key used to order buy (bid) orders in the BTreeMap.
///
/// BidKey implements reverse price ordering (highest price first) and
/// FIFO ordering at the same price level (lowest sequence first).
/// This ensures the best bid price is always at the front of the book.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct BidKey {
    /// The price level of this bid order.
    pub price: Fixed,
    /// Sequence number for FIFO ordering at the same price level.
    pub sequence: u64,
}

/// Equality for BidKey must agree with `Ord`, which compares price then sequence.
impl PartialEq for BidKey {
    fn eq(&self, other: &Self) -> bool {
        self.price == other.price && self.sequence == other.sequence
    }
}

impl Eq for BidKey {}

/// Ordering implementation for BidKey (buy orders).
///
/// Orders first by price descending (higher prices come first),
/// then by sequence ascending (earlier orders at same price come first).
impl Ord for BidKey {
    fn cmp(&self, other: &Self) -> Ordering {
        // Notice that the we flip the ordering on costs.
        // In case of a tie we compare positions - this step is necessary
        // to make implementations of `PartialEq` and `Ord` consistent.
        if self.price < other.price {
            Ordering::Greater
        } else if self.price > other.price {
            Ordering::Less
        } else {
            self.sequence.cmp(&other.sequence)
        }
    }
}

/// PartialOrd implementation delegating to Ord.
impl PartialOrd for BidKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Key used to order sell (ask) orders in the BTreeMap.
///
/// AskKey implements natural price ordering (lowest price first) and
/// FIFO ordering at the same price level (lowest sequence first).
/// This ensures the best ask price is always at the front of the book.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct AskKey {
    /// The price level of this ask order.
    pub price: Fixed,
    /// Sequence number for FIFO ordering at the same price level.
    pub sequence: u64,
}

/// Equality for AskKey must agree with `Ord`, which compares price then sequence.
impl PartialEq for AskKey {
    fn eq(&self, other: &Self) -> bool {
        self.price == other.price && self.sequence == other.sequence
    }
}

impl Eq for AskKey {}

/// Ordering implementation for AskKey (sell orders).
///
/// Orders first by price ascending (lower prices come first),
/// then by sequence ascending (earlier orders at same price come first).
impl Ord for AskKey {
    fn cmp(&self, other: &Self) -> Ordering {
        // Notice that the we flip the ordering on costs.
        // In case of a tie we compare positions - this step is necessary
        // to make implementations of `PartialEq` and `Ord` consistent.
        if self.price < other.price {
            Ordering::Less
        } else if self.price > other.price {
            Ordering::Greater
        } else {
            self.sequence.cmp(&other.sequence)
        }
    }
}

/// PartialOrd implementation delegating to Ord.
impl PartialOrd for AskKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Serialization utilities for BTreeMap to vector conversion.
///
/// This module provides custom serialization for BTreeMaps to work around
/// serde's limitations with float keys. Maps are serialized as vectors
/// of key-value pairs.
pub mod vectorize {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::iter::FromIterator;

    /// Serializes a map-like structure as a vector of key-value pairs.
    ///
    /// This allows serialization of maps with non-standard key types
    /// (like floats wrapped in structs) that serde wouldn't otherwise handle.
    pub fn serialize<'a, T, K, V, S>(target: T, ser: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        T: IntoIterator<Item = (&'a K, &'a V)>,
        K: Serialize + 'a,
        V: Serialize + 'a,
    {
        let container: Vec<_> = target.into_iter().collect();
        serde::Serialize::serialize(&container, ser)
    }

    /// Deserializes a vector of key-value pairs back into a map-like structure.
    ///
    /// Reverses the serialization performed by `serialize`.
    pub fn deserialize<'de, T, K, V, D>(des: D) -> Result<T, D::Error>
    where
        D: Deserializer<'de>,
        T: FromIterator<(K, V)>,
        K: Deserialize<'de>,
        V: Deserialize<'de>,
    {
        let container: Vec<_> = serde::Deserialize::deserialize(des)?;
        Ok(T::from_iter(container))
    }
}

/// Serializes the parked stops as a sequence of orders (the same wire shape as
/// the former `Vec<Order>`) while keeping them keyed by sequence in memory.
mod stop_orders {
    use super::Order;
    use serde::Deserialize;
    use serde::Deserializer;
    use serde::Serializer;
    use serde::ser::SerializeSeq;
    use std::collections::BTreeMap;

    pub fn serialize<S>(stops: &BTreeMap<u64, Order>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut sequence = serializer.serialize_seq(Some(stops.len()))?;
        for order in stops.values() {
            sequence.serialize_element(order)?;
        }
        sequence.end()
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<BTreeMap<u64, Order>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let orders = Vec::<Order>::deserialize(deserializer)?;
        Ok(orders
            .into_iter()
            .map(|order| (order.sequence, order))
            .collect())
    }
}

/// The main order book structure containing both bids and asks.
///
/// The order book maintains all active orders in two sorted collections:
/// - Bids (buy orders) sorted by price descending, then sequence ascending
/// - Asks (sell orders) sorted by price ascending, then sequence ascending
///
/// Stop orders are not in either map: while parked they are off the book,
/// invisible to matching and depth, and are held in `stops` in admission
/// order until a trade elects them.
///
/// This implements a standard price-time priority matching engine.
#[derive(Clone, Default, Serialize, Deserialize, Debug)]
pub struct OrderBook {
    /// Collection of buy orders (bids) sorted with best price first.
    #[serde(with = "vectorize")]
    pub bids: BTreeMap<BidKey, Order>,
    /// Collection of sell orders (asks) sorted with best price first.
    #[serde(with = "vectorize")]
    pub asks: BTreeMap<AskKey, Order>,
    /// Sequence counter for assigning order sequence numbers.
    pub sequence: u64,
    /// Parked stop orders keyed by their (globally unique) sequence, so
    /// admission order is the map's key order. Elected stops are removed and
    /// executed as immediate takers; they never rest.
    #[serde(default, with = "stop_orders")]
    pub stops: BTreeMap<u64, Order>,
    /// Trigger-ordered stop index plus the elected set. Derived from `stops`
    /// and the last trade price; rebuilt on snapshot restore.
    #[serde(skip)]
    stop_index: StopIndex,
    /// GTD/Day deadlines keyed by expiry, so a purge never rescans the book.
    /// Derived from the book and `stops`; rebuilt on snapshot restore.
    #[serde(skip)]
    expiries: ExpiryIndex,
    /// Keys of resting pegged orders, in the same order the two maps walk
    /// them. Lets `reprice_pegged` skip the ladder entirely when there are no
    /// pegs and visit only pegs on a deep book. Derived from the maps.
    #[serde(skip)]
    pegs: PegIndex,
    /// Sequences of every live order, whether resting or parked as a stop.
    /// Derived from the three authoritative maps; lets idempotency cleanup test
    /// liveness in O(log n) without materialising every live order.
    #[serde(skip)]
    live_sequences: HashSet<u64>,
    /// Non-pegged best bid/ask and last trade price seen by the previous peg
    /// pass. Repricing compares against this to skip pegs whose relevant
    /// reference did not move.
    #[serde(skip)]
    peg_references: Option<PegReferences>,
    /// Set whenever a book or trade change may have moved a peg reference.
    #[serde(skip)]
    peg_references_stale: bool,
    /// Reusable sequence buffer for trailing-stop updates. A print must visit
    /// trailing stops in trade order; keeping the buffer avoids one allocation
    /// per print.
    #[serde(skip)]
    trailing_scratch: Vec<u64>,
    /// Price of the most recent trade, if there has been one. This is what
    /// elects parked stops, so it is part of the replicated state.
    #[serde(default)]
    pub last_trade_price: Option<Fixed>,
    /// Transient journal of visible-depth changes for the market-data tap.
    /// Never part of a snapshot; drained after each applied entry.
    #[serde(skip)]
    pub depth_journal: Vec<DepthChange>,
    /// Whether book mutations append to [`OrderBook::depth_journal`]. Enabled
    /// once when a market-data tap is installed, so the matching loop pays one
    /// predictable branch per mutation and nothing else when it is off.
    #[serde(skip)]
    pub record_depth: bool,
}

/// A non-fatal fill reporting problem. These are not matching failures: the
/// fill is committed, but the named derived value is unavailable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchErrorCode {
    /// The quote notional (`price * quantity`) did not fit scale-18 `i128`.
    NotionalOverflow,
    /// The taker fee did not fit scale-18 `i128`.
    TakerFeeOverflow,
    /// The maker fee did not fit scale-18 `i128`.
    MakerFeeOverflow,
}

impl MatchErrorCode {
    /// Stable wire/JSON name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotionalOverflow => "notional_overflow",
            Self::TakerFeeOverflow => "taker_fee_overflow",
            Self::MakerFeeOverflow => "maker_fee_overflow",
        }
    }

    /// Inverse of [`Self::as_str`].
    pub fn from_name(value: &str) -> Option<Self> {
        match value {
            "notional_overflow" => Some(Self::NotionalOverflow),
            "taker_fee_overflow" => Some(Self::TakerFeeOverflow),
            "maker_fee_overflow" => Some(Self::MakerFeeOverflow),
            _ => None,
        }
    }

    const fn bit(self) -> u8 {
        match self {
            Self::NotionalOverflow => 1 << 0,
            Self::TakerFeeOverflow => 1 << 1,
            Self::MakerFeeOverflow => 1 << 2,
        }
    }

    const ALL: [Self; 3] = [
        Self::NotionalOverflow,
        Self::TakerFeeOverflow,
        Self::MakerFeeOverflow,
    ];
}

/// A set of non-fatal fill errors. Empty means every reported field is exact.
///
/// This is a copyable bitmask internally and a string array in JSON, for
/// example `["notional_overflow", "taker_fee_overflow"]`. An empty set is
/// serialized as `[]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct MatchErrors(u8);

impl MatchErrors {
    /// No errors.
    pub const NONE: Self = Self(0);
    /// Quote notional overflowed.
    pub const NOTIONAL_OVERFLOW: Self = Self(MatchErrorCode::NotionalOverflow.bit());
    /// Taker fee overflowed.
    pub const TAKER_FEE_OVERFLOW: Self = Self(MatchErrorCode::TakerFeeOverflow.bit());
    /// Maker fee overflowed.
    pub const MAKER_FEE_OVERFLOW: Self = Self(MatchErrorCode::MakerFeeOverflow.bit());
    const KNOWN_BITS: u8 =
        Self::NOTIONAL_OVERFLOW.0 | Self::TAKER_FEE_OVERFLOW.0 | Self::MAKER_FEE_OVERFLOW.0;

    /// Raw bitmask for the binary wire format.
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Rebuilds a set from wire bits. Unknown bits are rejected.
    pub const fn from_bits(bits: u8) -> Option<Self> {
        if bits & !Self::KNOWN_BITS == 0 {
            Some(Self(bits))
        } else {
            None
        }
    }

    /// Whether no error is set.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Adds a code to the set.
    pub fn insert(&mut self, code: MatchErrorCode) {
        self.0 |= code.bit();
    }

    /// Whether `code` is present.
    pub const fn contains(self, code: MatchErrorCode) -> bool {
        self.0 & code.bit() != 0
    }

    /// Iterates the set in stable code order.
    pub fn codes(self) -> impl Iterator<Item = MatchErrorCode> {
        MatchErrorCode::ALL
            .into_iter()
            .filter(move |code| self.contains(*code))
    }
}

impl std::ops::BitOr for MatchErrors {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for MatchErrors {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl Serialize for MatchErrors {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        if !serializer.is_human_readable() {
            return serializer.serialize_u8(self.0);
        }
        let mut seq = serializer.serialize_seq(Some(self.codes().count()))?;
        for code in self.codes() {
            seq.serialize_element(&code)?;
        }
        seq.end()
    }
}

impl<'de> Deserialize<'de> for MatchErrors {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        if !deserializer.is_human_readable() {
            let bits = u8::deserialize(deserializer)?;
            return Self::from_bits(bits)
                .ok_or_else(|| serde::de::Error::custom("unknown match error bits"));
        }
        deserializer.deserialize_any(MatchErrorsVisitor)
    }
}

struct MatchErrorsVisitor;

impl<'de> serde::de::Visitor<'de> for MatchErrorsVisitor {
    type Value = MatchErrors;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("an error code or an array of error codes")
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        MatchErrorCode::from_name(value)
            .map(|code| {
                let mut errors = MatchErrors::NONE;
                errors.insert(code);
                errors
            })
            .ok_or_else(|| E::custom(format!("unknown match error code: {value}")))
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: serde::de::SeqAccess<'de>,
    {
        let mut errors = MatchErrors::NONE;
        while let Some(code) = seq.next_element::<MatchErrorCode>()? {
            errors.insert(code);
        }
        Ok(errors)
    }
}

/// Represents the result of a successful order match.
///
/// A MatchResult is created when a taker order crosses the spread and
/// matches with one or more maker orders already in the book.
#[derive(Debug, Copy, Clone, Serialize, Deserialize)]
pub struct MatchResult {
    /// The incoming order that triggered the match.
    pub taker: Order,
    /// The resting order in the book that was matched against.
    pub maker: Order,
    /// The quantity that was matched between the two orders.
    pub matches: Fixed,
    /// Maker price × matched quantity, in quote units at scale 18. Zero when
    /// the notional does not fit the fixed-point range.
    pub notional: Fixed,
    /// Taker fee: positive = charge, negative = rebate. Zero when the fee
    /// cannot be represented exactly; see `error`.
    pub taker_fee: Fixed,
    /// Asset in which the taker fee is charged or rebated.
    pub taker_fee_asset: FeeAsset,
    /// Maker fee: positive = charge, negative = rebate. Zero when the fee
    /// cannot be represented exactly; see `error`.
    pub maker_fee: Fixed,
    /// Asset in which the maker fee is charged or rebated.
    pub maker_fee_asset: FeeAsset,
    /// Non-fatal reporting errors for this fill. Empty means every dependent
    /// field is exact. Only the affected values are zero: a base fee can remain
    /// exact when the quote notional overflowed. Downstream must not treat a
    /// zero value named by an error code as a real zero.
    pub error: MatchErrors,
}

/// Equality comparison for match results.
impl PartialEq for MatchResult {
    fn eq(&self, other: &Self) -> bool {
        (self.taker == other.taker)
            && (self.maker == other.maker)
            && (self.matches == other.matches)
            && (self.notional == other.notional)
            && (self.taker_fee == other.taker_fee)
            && (self.taker_fee_asset == other.taker_fee_asset)
            && (self.maker_fee == other.maker_fee)
            && (self.maker_fee_asset == other.maker_fee_asset)
            && (self.error == other.error)
    }
}

impl MatchResult {
    /// Creates a new MatchResult with the given orders and matched quantity.
    ///
    /// # Arguments
    ///
    /// * `taker` - The incoming order that triggered the match
    /// * `maker` - The resting order in the book
    /// * `matches` - The quantity that was matched
    pub fn new(taker: &Order, maker: &Order, matches: impl Into<Fixed>) -> Self {
        Self::new_with_policy(taker, maker, matches, FeeAssetPolicy::Received)
    }

    /// Creates a fill and computes fees according to a pair-level fee policy.
    pub fn new_with_policy(
        taker: &Order,
        maker: &Order,
        matches: impl Into<Fixed>,
        policy: FeeAssetPolicy,
    ) -> Self {
        let matches = matches.into();
        let notional = Fixed::notional(maker.price, matches);
        let taker_fee_asset = policy.fee_asset(taker.side);
        let maker_fee_asset = policy.fee_asset(maker.side);
        let fee = |asset: FeeAsset, rate: Fixed| match asset {
            FeeAsset::Base => matches.checked_mul(rate),
            FeeAsset::Quote => notional.and_then(|value| value.checked_mul(rate)),
        };
        let taker_fee = fee(taker_fee_asset, taker.taker_fee_rate);
        let maker_fee = fee(maker_fee_asset, maker.maker_fee_rate);
        let mut error = MatchErrors::NONE;
        if notional.is_none() {
            error |= MatchErrors::NOTIONAL_OVERFLOW;
        }
        if taker_fee.is_none() {
            error |= MatchErrors::TAKER_FEE_OVERFLOW;
        }
        if maker_fee.is_none() {
            error |= MatchErrors::MAKER_FEE_OVERFLOW;
        }
        Self {
            taker: *taker,
            maker: *maker,
            matches,
            notional: notional.unwrap_or(Fixed::ZERO),
            taker_fee: taker_fee.unwrap_or(Fixed::ZERO),
            taker_fee_asset,
            maker_fee: maker_fee.unwrap_or(Fixed::ZERO),
            maker_fee_asset,
            error,
        }
    }

    /// Exact quote notional, or `None` when `notional_overflow` is set.
    ///
    /// This is the recommended consumer accessor: the `notional` field uses
    /// zero as the unavailable sentinel, while `error` says whether that zero
    /// is real.
    pub fn exact_notional(&self) -> Option<Fixed> {
        (!self.error.contains(MatchErrorCode::NotionalOverflow)).then_some(self.notional)
    }

    /// Exact taker fee, or `None` when `taker_fee_overflow` is set.
    pub fn exact_taker_fee(&self) -> Option<Fixed> {
        (!self.error.contains(MatchErrorCode::TakerFeeOverflow)).then_some(self.taker_fee)
    }

    /// Exact maker fee, or `None` when `maker_fee_overflow` is set.
    pub fn exact_maker_fee(&self) -> Option<Fixed> {
        (!self.error.contains(MatchErrorCode::MakerFeeOverflow)).then_some(self.maker_fee)
    }
}

/// How the sweep tracks the taker's remaining size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SweepMode {
    Base,
    BuyQuote,
    SellQuote,
}

/// One maker cancelled by self-trade prevention, with the number of fills that
/// had already been emitted before the cancellation. The state machine uses
/// `after_fills` to interleave `Cancelled` events with `Fill` events.
#[derive(Debug, Clone, Copy)]
pub struct StpCancel {
    /// The maker order removed from the book.
    pub order: Order,
    /// Number of fills emitted before this cancellation.
    pub after_fills: usize,
}

/// Everything one submitted order did to the book: what
/// [`OrderBook::execute_order`] reports so the state machine can turn it into
/// events and a response.
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    /// Replicated market/mutation sequence assigned to this submission. For a
    /// `Place` it is also the taker order's sequence.
    pub market_seq: u64,
    /// Resting orders evicted by the automatic GTD purge before this request
    /// was applied, in deterministic order.
    pub expired: Vec<Order>,
    /// Trades the submitted order executed, in execution order.
    pub fills: Vec<MatchResult>,
    /// Open volume the submission left resting in the book (the visible
    /// tranche for an iceberg); `None` when nothing rests.
    pub resting: Option<Fixed>,
    /// Volume of the submission that was cancelled without executing (an IOC
    /// remainder, a market remainder, or FOK rounding dust).
    pub cancelled: Option<Fixed>,
    /// Why the submission's remainder was cancelled; set for an STP aggressor
    /// cancellation.
    pub cancel_reason: Option<RejectReason>,
    /// Same-owner makers cancelled by STP, in match order.
    pub stp_cancelled: Vec<StpCancel>,
    /// The order was parked off the book as a stop order.
    pub parked: bool,
    /// The order was refused outright; it never entered the book.
    pub rejected: Option<RejectReason>,
    /// Parked stops the submission's trades elected, in execution order.
    pub triggers: Vec<StopExecution>,
}

/// One elected stop order: its election, its child execution, and what the
/// child could not execute.
#[derive(Debug, Clone)]
pub struct StopExecution {
    /// The stop as it was parked, with its open volume at election time.
    pub stop: Order,
    /// Last trade price that elected the stop.
    pub trigger_price: Fixed,
    /// Trades the stop's child executed (printed at maker prices).
    pub fills: Vec<MatchResult>,
    /// Child volume that could not execute; cancelled, never rested.
    pub cancelled: Option<Fixed>,
    /// Why the child remainder was cancelled; set for an STP aggressor
    /// cancellation.
    pub cancel_reason: Option<RejectReason>,
    /// Same-owner makers cancelled by the child's STP policy.
    pub stp_cancelled: Vec<StpCancel>,
}

/// A successful amendment: the order as it now rests, plus where it came from.
#[derive(Debug, Clone)]
pub struct Amendment {
    /// Replicated market/mutation sequence assigned to this amendment.
    pub market_seq: u64,
    /// The resting order after the amendment. Its `sequence` is the identity to
    /// use from now on.
    pub order: Order,
    /// Sequence the order had before the amendment.
    pub previous_sequence: u64,
    /// Price the order rested at before the amendment.
    pub previous_price: Fixed,
    /// Open volume the order had before the amendment.
    pub previous_volume: Fixed,
}

/// One pegged-order reprice result. The state machine turns these into
/// `Amended` or `Cancelled` events after the request's primary events.
#[derive(Debug, Clone)]
pub enum PegUpdate {
    /// The peg's target changed and the order was re-inserted.
    Amended(Amendment),
    /// The peg lost its reference or would cross; it was removed.
    Cancelled {
        /// The order as it rested before removal.
        order: Order,
        /// Why it was cancelled.
        reason: RejectReason,
    },
}

/// Why an amendment was refused. Nothing changes on any of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmendError {
    /// No resting order matches the key (side + current price + sequence).
    NotFound,
    /// The order does not rest on the book (a market order or a non-stop
    /// passed to a stop-only path).
    NotResting,
    /// The order type cannot be amended this way (a stop-market given a limit
    /// price, or a plain order given a stop trigger).
    UnsupportedType,
    /// The new price is not a positive finite number.
    InvalidPrice,
    /// The new volume is not a positive finite number.
    InvalidVolume,
    /// The new price would cross the opposite side.
    WouldCross,
    /// The new stop trigger is already elected by the last trade price.
    StopWouldTrigger,
    /// A pegged order's new target would cross the opposite touch.
    PegWouldCross,
    /// A pegged order has no non-pegged reference for its target.
    PegReferenceUnavailable,
}

impl AmendError {
    /// Maps the error onto the reason published on a `rejected` event.
    pub fn reason(self) -> RejectReason {
        match self {
            AmendError::NotFound => RejectReason::OrderNotFound,
            AmendError::NotResting | AmendError::UnsupportedType => RejectReason::UnsupportedOrder,
            AmendError::InvalidPrice | AmendError::InvalidVolume => RejectReason::InvalidOrder,
            AmendError::WouldCross => RejectReason::AmendWouldCross,
            AmendError::StopWouldTrigger => RejectReason::StopWouldTrigger,
            AmendError::PegWouldCross => RejectReason::PegWouldCross,
            AmendError::PegReferenceUnavailable => RejectReason::PegReferenceUnavailable,
        }
    }
}

/// One aggregated price level of the book, as returned by [`OrderBook::depth`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DepthLevel {
    /// Price of the level, scale 18.
    pub price: Fixed,
    /// Total visible volume resting at the level (hidden iceberg reserve is
    /// excluded, matching what the book itself can trade), scale 18.
    pub volume: Fixed,
    /// Number of orders at the level.
    pub orders: u32,
}

/// A net change to one visible price level, recorded while the book mutates.
///
/// The journal is a transient tap for market-data derivation: it carries only
/// values the book operation already knows, so recording it costs one push and
/// never walks the tree. It is disabled unless a market-data tap is attached.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DepthChange {
    /// Side of the book the level belongs to.
    pub side: OrderSide,
    /// Price of the level, scale 18.
    pub price: Fixed,
    /// Change in visible resting volume (hidden iceberg reserve is excluded),
    /// scale 18.
    pub delta_volume: Fixed,
    /// Change in the number of resting orders at the level.
    pub delta_orders: i32,
}

/// Derived index of resting pegged orders.
///
/// Keys are held in the same order as the two ladders, so a peg pass produces
/// exactly the same amendments and cancellations as a full scan would.
#[derive(Clone, Debug, Default)]
struct PegIndex {
    bids: BTreeSet<BidKey>,
    asks: BTreeSet<AskKey>,
}

/// The external prices a pegged order can reference, captured once per pass.
///
/// `None` means the reference is currently unavailable, which is different
/// from a price that has never been observed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PegReferences {
    non_pegged_bid: Option<Fixed>,
    non_pegged_ask: Option<Fixed>,
    last_trade: Option<Fixed>,
}

impl PegIndex {
    fn is_empty(&self) -> bool {
        self.bids.is_empty() && self.asks.is_empty()
    }

    fn insert(&mut self, order: &Order) {
        if !order.is_pegged() {
            return;
        }
        match order.side {
            OrderSide::Buy => {
                self.bids.insert(BidKey {
                    price: order.price,
                    sequence: order.sequence,
                });
            }
            OrderSide::Sell => {
                self.asks.insert(AskKey {
                    price: order.price,
                    sequence: order.sequence,
                });
            }
        }
    }

    fn remove(&mut self, order: &Order) {
        if !order.is_pegged() {
            return;
        }
        match order.side {
            OrderSide::Buy => {
                self.bids.remove(&BidKey {
                    price: order.price,
                    sequence: order.sequence,
                });
            }
            OrderSide::Sell => {
                self.asks.remove(&AskKey {
                    price: order.price,
                    sequence: order.sequence,
                });
            }
        }
    }

    /// Moves an order that was re-inserted under a fresh sequence.
    fn reinsert(&mut self, old: &Order, new: &Order) {
        self.remove(old);
        self.insert(new);
    }

    #[cfg(test)]
    fn assert_matches(&self, bids: &BTreeMap<BidKey, Order>, asks: &BTreeMap<AskKey, Order>) {
        let expected_bids: BTreeSet<BidKey> = bids
            .iter()
            .filter(|(_, order)| order.is_pegged())
            .map(|(key, _)| *key)
            .collect();
        let expected_asks: BTreeSet<AskKey> = asks
            .iter()
            .filter(|(_, order)| order.is_pegged())
            .map(|(key, _)| *key)
            .collect();
        assert_eq!(self.bids, expected_bids, "pegged bid index diverged");
        assert_eq!(self.asks, expected_asks, "pegged ask index diverged");
    }
}

/// Shared mutable state threaded through one sweep of a resting side.
struct SweepContext<'a> {
    config: &'a SymbolConfig,
    record: bool,
    journal: &'a mut Vec<DepthChange>,
    expiries: &'a mut ExpiryIndex,
    pegs: &'a mut PegIndex,
    live: &'a mut HashSet<u64>,
    track_expiry: bool,
    stp_cancelled: &'a mut Vec<StpCancel>,
}

/// Validates the price, volume and trigger fields of an amendment request.
fn validate_amend_inputs(
    key: &Order,
    price: Option<Fixed>,
    volume: Option<Fixed>,
) -> Result<(), AmendError> {
    if let Some(price) = price
        && !(price.is_finite() && price > Fixed::ZERO)
    {
        return Err(AmendError::InvalidPrice);
    }
    if let Some(volume) = volume
        && !(volume.is_finite() && volume > Fixed::ZERO)
    {
        return Err(AmendError::InvalidVolume);
    }
    if !key.stop_price.is_finite() || key.stop_price < Fixed::ZERO {
        return Err(AmendError::InvalidPrice);
    }
    if !key.trail_offset.is_finite() || key.trail_offset < Fixed::ZERO {
        return Err(AmendError::InvalidPrice);
    }
    Ok(())
}

/// Returns the new trigger and effective trailing offset for a parked stop.
///
/// A fixed stop may update `stop_price`; a trailing stop may update
/// `trail_offset` and derives its trigger from the stored reference. Mixing
/// the two forms is refused.
fn amended_stop_trigger(stop: &Order, key: &Order) -> Result<(Fixed, Fixed), AmendError> {
    if !stop.is_trailing_stop() {
        if key.trail_offset > Fixed::ZERO {
            return Err(AmendError::UnsupportedType);
        }
        let trigger = if key.stop_price > Fixed::ZERO {
            key.stop_price
        } else {
            stop.stop_price
        };
        return Ok((trigger, stop.trail_offset));
    }

    if key.stop_price > Fixed::ZERO && key.stop_price != stop.stop_price {
        return Err(AmendError::UnsupportedType);
    }
    let new_offset = if key.trail_offset > Fixed::ZERO {
        key.trail_offset
    } else {
        stop.trail_offset
    };
    let trigger = if stop.trail_reference > Fixed::ZERO {
        match stop.side {
            OrderSide::Buy => stop.trail_reference + new_offset,
            OrderSide::Sell => stop.trail_reference - new_offset,
        }
    } else {
        Fixed::ZERO
    };
    Ok((trigger, new_offset))
}

/// `true` when a print at `last` elects a stop at `trigger`.
fn stop_is_elected(side: OrderSide, last: Fixed, trigger: Fixed) -> bool {
    match side {
        OrderSide::Buy => last >= trigger,
        OrderSide::Sell => last <= trigger,
    }
}

/// Maps a peg rejection to the amendment-specific error.
fn peg_amend_error(reason: RejectReason) -> AmendError {
    match reason {
        RejectReason::PegWouldCross => AmendError::PegWouldCross,
        RejectReason::PegReferenceUnavailable => AmendError::PegReferenceUnavailable,
        _ => AmendError::InvalidPrice,
    }
}

/// Applies a validated amendment to one side of the book.
///
/// Returns the amendment and whether the order was re-inserted (which costs a
/// new sequence, so the caller must advance the counter).
#[derive(Clone, Copy)]
struct AmendValues {
    price: Fixed,
    open_volume: Fixed,
    peg_offset: Option<Fixed>,
}

fn amend_in_map<K: Ord>(
    map: &mut BTreeMap<K, Order>,
    key: K,
    stored: Order,
    values: AmendValues,
    market_seq: u64,
    make_key: impl Fn(Fixed, u64) -> K,
) -> (Amendment, bool) {
    let new_price = values.price;
    let new_open_volume = values.open_volume;
    let new_peg_offset = values.peg_offset;
    let previous_sequence = stored.sequence;
    let previous_price = stored.price;
    let previous_volume = stored.open_volume();
    let (visible, hidden) = if stored.display_volume > Fixed::ZERO {
        let visible = stored.display_volume.min(new_open_volume);
        (visible, new_open_volume - visible)
    } else {
        (new_open_volume, Fixed::ZERO)
    };

    if new_price == stored.price && new_open_volume <= previous_volume {
        // A same-price reduction keeps time priority, so the key survives.
        let entry = map.get_mut(&key).expect("the caller looked the key up");
        entry.volume = visible;
        entry.hidden_volume = hidden;
        if let Some(offset) = new_peg_offset {
            entry.peg_offset = offset;
        }
        return (
            Amendment {
                market_seq,
                order: *entry,
                previous_sequence,
                previous_price,
                previous_volume,
            },
            false,
        );
    }

    // Price changes and size increases lose time priority: re-insert the order
    // under a fresh sequence so it queues behind everyone already at the level.
    map.remove(&key).expect("the caller looked the key up");
    let mut updated = stored;
    updated.price = new_price;
    updated.volume = visible;
    updated.hidden_volume = hidden;
    updated.sequence = market_seq;
    if let Some(offset) = new_peg_offset {
        updated.peg_offset = offset;
    }
    map.insert(make_key(new_price, market_seq), updated);

    (
        Amendment {
            market_seq,
            order: updated,
            previous_sequence,
            previous_price,
            previous_volume,
        },
        true,
    )
}

/// Whether two orders share a non-anonymous owner for STP.
fn same_owner(taker: &Order, maker: &Order) -> bool {
    match (taker.owner_id, maker.owner_id) {
        (Some(taker), Some(maker)) => taker == maker,
        _ => false,
    }
}

#[cfg(test)]
mod tests;
