use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use actix_web::http::StatusCode;
use actix_web::web::Bytes;
use serde::Deserialize;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use serde_json::json;
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::Notify;

use matchengine_ledger::client::ClientError as LedgerClientError;
use matchengine_ledger::types::LedgerCommand;
use matchengine_ledger::types::OrderState;
use matchengine_ledger::types::OrderView;
use matchengine_ledger::types::OutboxState;
use matchengine_ledger::types::engine_amend_key;
use matchengine_ledger::types::engine_cancel_key;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::types::BridgeDirection as OptionBridgeDirection;
use matchengine_options_ledger::types::OptionContractSpec;
use matchengine_perp_ledger::types::BRIDGE_REF_NAMESPACE;
use matchengine_perp_ledger::types::BridgeDirection;
use matchengine_perp_ledger::types::BridgeTransferView;
use matchengine_perp_ledger::types::ConditionalOrderView;
use matchengine_perp_ledger::types::TriggerKind;
use matchengine_raft::match_result::EventId;
use matchengine_raft::match_result::MatchEvent;
use matchengine_raft::match_result::MatchEventKind;
use matchengine_raft::network::api::EventsStatus;
use matchengine_raft::network::api::OrderCounts;
use matchengine_raft::network::api::OrderPage;
use matchengine_raft::network::grpc::app::EngineWriteResult;
use matchengine_raft::order_book::DepthLevel;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::MAX_FEE_RATE;
use matchengine_raft::order_book::MIN_FEE_RATE;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::order_book::OrderType;
use matchengine_raft::order_book::SymbolConfig;
use matchengine_raft::order_book::TimeInForce;
use matchengine_raft::order_book::VolumeUnit;
use matchengine_raft::store::MatchEngineRequest;
use matchengine_raft::store::MatchEngineResponse;
use matchengine_service::Hop;
use matchengine_service::LatencyMetrics;

use crate::delivery_flow::DeliveryEnforcement;
use crate::delivery_flow::validate_order_shape as validate_delivery_order_shape;
use crate::engine_grpc::EngineGrpcClient;
use crate::freeze::AssetFreeze;
use crate::freeze::FreezeEstimate;
use crate::freeze::OrderEconomics;
use crate::freeze::Product;
use crate::freeze::estimate_delivery_contract_ledger_economics;
use crate::freeze::estimate_delivery_contract_ticket_economics;
use crate::freeze::estimate_delivery_ledger_economics;
use crate::freeze::estimate_delivery_ticket_economics;
use crate::freeze::estimate_order_economics;
use crate::freeze::estimate_perp_ledger_economics;
use crate::freeze::estimate_ticket_economics;
use crate::freeze::market_protection_price;
use crate::freeze::perpetual_supported;
use crate::freeze::summarize_freezes;
use crate::freeze::validate_leverage;
use crate::ledger_flow::AssetBalance;
use crate::ledger_flow::LedgerEnforcement;
use crate::ledger_flow::LedgerIntent;
use crate::ledger_flow::validate_spot_order_terms;
use crate::market_hours::MarketCalendar;
use crate::market_hours::MarketHoursSpec;
use crate::market_hours::MarketHoursView;
use crate::market_hours::phase_allows_trading;
use crate::options_flow::OptionsEnforcement;
use crate::perp_flow::PerpEnforcement;
use crate::perp_flow::validate_order_shape;

pub const MAX_STATE_ORDERS: usize = matchengine_raft::network::api::MAX_ORDER_READ_PAGE;
/// Bound the number of per-user state snapshots held by one BFF target.
const MAX_STATE_CACHE_ENTRIES: usize = 256;
pub const DEFAULT_EVENTS_LIMIT: usize = 100;
pub const SCHEMA_VERSION: u8 = 3;
/// Hard cap for a synchronous order wait (`wait_ms`/`waitMs`). Older clients
/// keep the compatibility default (0 = immediate, or RESULT/FULL 1000 ms).
pub const MAX_ORDER_WAIT_MS: u64 = 2_000;

/// Normalize an internal intent state plus pending flags to the public
/// lifecycle enum shared by the BFF and Binance-shaped routes (#63b).
/// Public exchange statuses that mean the order can no longer rest or trade.
pub(crate) fn terminal_exchange_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_uppercase().as_str(),
        "FILLED" | "CANCELED" | "CANCELLED" | "REJECTED" | "EXPIRED"
    )
}

pub(crate) fn lifecycle_status(state: &str, cancel_pending: bool, amend_pending: bool) -> String {
    let normalized = state.trim().to_ascii_lowercase();
    let terminal = matches!(
        normalized.as_str(),
        "filled" | "cancelled" | "canceled" | "rejected" | "expired" | "unknown"
    );
    if !terminal {
        if cancel_pending || normalized == "pending_cancel" {
            return "PENDING_CANCEL".to_string();
        }
        if amend_pending || normalized == "pending_amend" {
            return "PENDING_AMEND".to_string();
        }
    }
    match normalized.as_str() {
        "pending_submit" | "pending_new" | "unknown" => "PENDING_NEW",
        "open" | "new" | "accepted" => "NEW",
        "partially_filled" => "PARTIALLY_FILLED",
        "filled" => "FILLED",
        "cancelled" | "canceled" | "pending_cancel" => "CANCELED",
        "rejected" => "REJECTED",
        "expired" => "EXPIRED",
        "pending_amend" => "PENDING_AMEND",
        _ => "PENDING_NEW",
    }
    .to_string()
}
static NEXT_WALLET_REF: AtomicU64 = AtomicU64::new(1);
/// Default BFF wait after a ledger intent. `0` returns as soon as
/// `PlaceIntent`/`CancelIntent`/`AmendIntent` is durable: placement is the
/// reservation, and the dispatcher's engine write plus settlement is
/// execution. A positive value opts into waiting for the dispatcher bind and
/// returns the engine sequence synchronously.
pub const DEFAULT_ORDER_WAIT_MS: u64 = 0;
const PERPETUAL_POLICY_HINT: &str =
    "linear perpetual requires fee_asset_policy=quote; configure the symbol before trading";
/// A 1 Hz desk poll must not clone the whole engine book on every request.
/// 250 ms is short enough that an external fill is visible on the next poll,
/// while concurrent/consecutive pollers share one full-book read.
/// Full desk-state snapshot TTL. Client polls at ~1 Hz should all read the
/// same cached snapshot; a successful write invalidates it immediately.
const STATE_CACHE_TTL: Duration = Duration::from_millis(1_000);
/// Serialized `/api/v1/state` response cache window. Sub-10 ms poll bursts hit
/// the cached JSON bytes instead of re-cloning and re-serializing the snapshot;
/// local writes clear it immediately and out-of-process updates become visible
/// within this bounded window (a few millisecond poll coalescing, not a 1 s
/// snapshot cache).
const STATE_JSON_CACHE_TTL: Duration = Duration::from_millis(10);
/// Short poll-coalescing window for serialized `/api/v1/events` pages. A burst
/// of identical `wait_ms=0` polls shares one engine event read and one JSON
/// serialization; new events/cursors become visible within this bounded window
/// (`wait_ms>0` long-polls bypass the cache).
const EVENTS_JSON_CACHE_TTL: Duration = Duration::from_millis(10);
/// Bounds for transient serialized-body cache maps. Entries are keyed by query
/// shape/cursor; clearing on the cap keeps a long-running poller with moving
/// cursors or many users from growing the maps without bound.
const MAX_STATE_JSON_CACHE_ENTRIES: usize = 256;
const MAX_STATE_FULL_JSON_CACHE_ENTRIES: usize = 256;
const MAX_EVENTS_JSON_CACHE_ENTRIES: usize = 64;
/// Poll-coalescing window for serialized full state responses that embed the
/// backends catalog (`include_backends=true`).
const STATE_FULL_JSON_CACHE_TTL: Duration = Duration::from_millis(10);
/// Poll-coalescing window for the serialized `/api/v1/backends` body; after it
/// elapses the body is revalidated against the options/delivery ledger applied
/// sequences, target phases and catalog revision.
const BACKENDS_JSON_CACHE_TTL: Duration = Duration::from_millis(10);
/// Shared full-book snapshot TTL. One engine read serves every user/depth
/// view for this window; the BFF filters by owner locally.
const FULL_BOOK_CACHE_TTL: Duration = Duration::from_millis(1_000);
/// Bounded private-stream wait for the dispatcher's bind/confirm ledger entry
/// to become visible after the engine event itself. With the adaptive delays
/// below this covers ~29 ms before falling back to a fresh engine-book read.
const STREAM_ORDER_BIND_ATTEMPTS: usize = 8;
/// Replicated symbol configuration is immutable once trading starts. Cache the
/// read briefly to remove a per-placement engine RPC; `ConfigureSymbol` clears
/// the cache immediately and the engine remains authoritative for rejection.
const SYMBOL_CONFIG_CACHE_TTL: Duration = Duration::from_millis(1_000);
/// How long a ledger target-status probe (the close-only gate that overrides
/// the catalog phase) may be reused before refreshing again.
const LEDGER_PHASE_TTL: Duration = Duration::from_millis(500);
/// Bound the phase probe so a slow/unreachable ledger cannot stall the phase
/// and catalog endpoints.
const LEDGER_PHASE_PROBE_TIMEOUT: Duration = Duration::from_millis(750);

/// Product-neutral order projection used by the Binance-shaped order routes.
#[derive(Debug, Clone)]
pub(crate) struct ExchangeOrderSummary {
    pub intent_id: u128,
    pub user: u64,
    pub created_seq: u64,
    pub engine_sequence: Option<u64>,
    pub price: Fixed,
    pub volume: Fixed,
    pub filled_volume: Fixed,
    pub status: String,
    pub client_order_id: Option<String>,
    pub engine_order: Order,
    pub side_buy: bool,
    /// Authoritative derivative leverage from the ledger order view.
    pub leverage: Option<u32>,
    /// Authoritative derivative reduce-only flag from the ledger order view.
    pub reduce_only: bool,
}

/// User-facing order terms for the terminal's private snapshot and
/// Binance-shaped openOrders extension. Internal engine fields the terminal
/// never displays (owner id, symbol id, trailing/peg metadata) are omitted.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct DeskOrderTerms {
    pub sequence: u64,
    pub side: OrderSide,
    pub price: Fixed,
    pub volume: Fixed,
    pub live: OrderType,
    pub tif: TimeInForce,
    pub post_only: bool,
    pub display_volume: Fixed,
    pub hidden_volume: Fixed,
    pub stop_price: Fixed,
    pub volume_unit: VolumeUnit,
    pub maker_fee_rate: Fixed,
    pub taker_fee_rate: Fixed,
}

impl DeskOrderTerms {
    pub(crate) fn from_order(order: &Order) -> Self {
        Self {
            sequence: order.sequence,
            side: order.side,
            price: order.price,
            volume: order.volume,
            live: order.live,
            tif: order.tif,
            post_only: order.post_only,
            display_volume: order.display_volume,
            hidden_volume: order.hidden_volume,
            stop_price: order.stop_price,
            volume_unit: order.volume_unit,
            maker_fee_rate: order.maker_fee_rate,
            taker_fee_rate: order.taker_fee_rate,
        }
    }
}

/// One user-scoped open order with its freeze estimate. `parked` marks an
/// off-book stop so callers can split resting orders from parked stops
/// without querying the engine book internals.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct DeskOrderProjection {
    pub order: DeskOrderTerms,
    pub economics: Option<OrderEconomics>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leverage: Option<u32>,
    pub parked: bool,
}

#[derive(Clone)]
pub(crate) struct DeskUserOrder {
    pub engine_order: Order,
    pub projection: DeskOrderProjection,
    pub summary: Option<ExchangeOrderSummary>,
}

#[derive(Debug, Clone)]
struct EffectivePhase {
    phase: String,
    checked_at: Option<Instant>,
}
/// A perp<->options transfer is two durable spot-hub bridge legs. Wait for
/// the first (source -> spot) leg before creating the second, bounded so an
/// HTTP request still returns promptly; a retry with the same client id
/// resumes the route because both legs are idempotent.
const HUB_LEG_WAIT: Duration = Duration::from_millis(3_000);
const HUB_LEG_POLL: Duration = Duration::from_millis(100);

/// One Raft member used by the order system for leader discovery/failover.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineMemberSpec {
    pub node_id: u64,
    pub addr: String,
}

/// One configured order-system target. A target points at one engine
/// cluster/process that serves exactly one trading symbol.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetSpec {
    /// Stable stream/selection id, e.g. `gbpusd`.
    pub id: String,
    /// Display label, e.g. `GBP/USD`.
    #[serde(default)]
    pub label: String,
    /// HTTP address of a running engine node.
    pub engine: String,
    /// Raft node id of the engine at `engine`.
    #[serde(default = "default_engine_id")]
    pub engine_id: u64,
    /// Spot cash or the demo-only perpetual margin overlay.
    #[serde(default)]
    pub product: Product,
    /// LiveContract lifecycle phase (`trading`, `close_only`, `settling`, ...).
    /// Empty on a target file without the projection.
    #[serde(default)]
    pub phase: String,
    /// Per-family LiveContract chain revision; 0 when unprojected.
    #[serde(default)]
    pub chain_revision: u64,
    /// LiveContract family group (`QQQ-261225`); empty when unprojected.
    #[serde(default)]
    pub group: String,
    /// All Raft members of the engine cluster. The gRPC client uses them for
    /// leader discovery, so a rolling pod reboot does not strand order entry.
    #[serde(default)]
    pub engine_members: Vec<EngineMemberSpec>,
    /// Ledger API address (`host:port` or an `http://` URI). When set, spot
    /// orders reserve funds and create a durable intent before the engine
    /// write. A Kubernetes service DNS name is accepted.
    #[serde(default)]
    pub ledger_addr: Option<String>,
    /// Stable ledger target id. Defaults to a hash of `id`.
    #[serde(default)]
    pub ledger_target: Option<u64>,
    /// Routed spot-ledger shard endpoints with half-open user ranges. When
    /// present, `ledger_addr` stays the primary/legacy endpoint and user
    /// requests route to the shard that owns the user.
    #[serde(default)]
    pub ledger_shards: Vec<crate::routing::ShardEndpoint>,
    /// Per-target override for the mutation path. `auto` (the default) uses
    /// the ledger outbox whenever `ledgerAddr` is set, otherwise the legacy
    /// inline engine write.
    #[serde(default)]
    pub order_entry: Option<OrderEntryMode>,
    /// Perp-ledger API address for a perpetual target. Spot targets use
    /// `ledgerAddr`; a single BFF process can carry both.
    #[serde(default)]
    pub perp_ledger_addr: Option<String>,
    /// Routed perp-ledger shard endpoints with half-open user ranges. When
    /// present, `perp_ledger_addr` stays the primary/legacy endpoint.
    #[serde(default)]
    pub perp_ledger_shards: Vec<crate::routing::ShardEndpoint>,
    /// Replicated perp instrument id. Defaults to 1 for the demo.
    #[serde(default)]
    pub perp_instrument: Option<u32>,
    /// Perp-ledger engine target id. Defaults to the target's ledger id.
    #[serde(default)]
    pub perp_target: Option<u64>,
    /// Index/mark service address (`host:port` or an `http://` URI). When set,
    /// risk-increasing perp placements read the live mark and enforce the
    /// instrument's staleness/health/price-band policy before any ledger or
    /// engine write. The mark itself is never stored on the ledger here.
    #[serde(default)]
    pub perp_mark_addr: Option<String>,
    /// Delivery-ledger API address for an inverse delivery-futures target.
    #[serde(default)]
    pub delivery_ledger_addr: Option<String>,
    /// Routed delivery-ledger shard endpoints with half-open user ranges. When
    /// present, `delivery_ledger_addr` stays the primary/legacy endpoint.
    #[serde(default)]
    pub delivery_ledger_shards: Vec<crate::routing::ShardEndpoint>,
    /// Replicated delivery contract id served by this target's engine.
    #[serde(default)]
    pub delivery_contract: Option<u32>,
    /// Delivery-ledger engine target id. Defaults to `ledgerTarget`, then to a
    /// hash of the target id.
    #[serde(default)]
    pub delivery_target: Option<u64>,
    /// Off-ledger delivery mark service address (`host:port` or an `http://`
    /// URI). Risk-increasing placements read `/v1/mark/{contract}` and enforce
    /// health/freshness/price-band gates.
    #[serde(default)]
    pub delivery_mark_addr: Option<String>,
    #[serde(default)]
    pub delivery_expiry_ts: Option<u64>,
    #[serde(default)]
    pub delivery_last_trade_ts: Option<u64>,
    #[serde(default)]
    pub delivery_settlement_ts: Option<u64>,
    #[serde(default)]
    pub delivery_contract_type: Option<String>,
    #[serde(default)]
    pub delivery_display_alias: Option<String>,
    #[serde(default)]
    pub delivery_multiplier: Option<String>,
    /// Options-ledger API address for an options target. The options ledger
    /// owns USD collateral, premium/IM holds, intents and positions.
    #[serde(default)]
    pub options_ledger_addr: Option<String>,
    /// Replicated option contract id served by this target's engine.
    #[serde(default)]
    pub options_contract: Option<u32>,
    /// Options-ledger engine target id. Defaults to `ledgerTarget`, then to a
    /// hash of the target id.
    #[serde(default)]
    pub options_target: Option<u64>,
    /// Off-ledger pricer address (`host:port` or an `http://` URI) used for
    /// mark/IV/Greeks, the chain view and the index price.
    #[serde(default)]
    pub options_pricer_addr: Option<String>,
    /// Optional market-data service address for `/klines` history.
    #[serde(default)]
    pub market_data_addr: Option<String>,
    /// Symbol name the market-data service uses for this target. Defaults to
    /// the target id.
    #[serde(default)]
    pub market_data_symbol: Option<String>,
    /// Binance/FIX-style underlying name (`QQQ` or `QQQUSD`). The option
    /// symbol uses the base code (`QQQ-261225-500-C`).
    #[serde(default)]
    pub options_underlying: Option<String>,
    /// Option series terms for catalog-derived symbol routing. When present,
    /// `options_backend_by_symbol` matches the API symbol locally instead of
    /// reading every backend's contract.
    #[serde(default)]
    pub options_expiry_ts: Option<u64>,
    #[serde(default)]
    pub options_strike: Option<String>,
    #[serde(default)]
    pub options_right: Option<String>,
    /// Option contract multiplier (`100` shares per contract for QQQ/USD).
    /// Additive catalog metadata (#63g).
    #[serde(default)]
    pub options_multiplier: Option<String>,
    /// Option expiry/cutoff window projected from the OptionExpiry/LiveContract
    /// catalog (#63h): last trade timestamp, settlement timestamp and the
    /// close-only cutoff timestamp (`lastTradeTs - cutoffMs`).
    #[serde(default)]
    pub options_last_trade_ts: Option<u64>,
    #[serde(default)]
    pub options_settlement_ts: Option<u64>,
    #[serde(default)]
    pub options_cutoff_time: Option<u64>,
    /// Symbol-level display/acceptance accuracy projected from the
    /// LiveContract billboard (prices).
    #[serde(default)]
    pub price_decimals: Option<u8>,
    #[serde(default)]
    pub price_tick: Option<String>,
    /// Symbol-level display/acceptance accuracy for base/contract volume.
    #[serde(default)]
    pub quantity_decimals: Option<u8>,
    #[serde(default)]
    pub quantity_step: Option<String>,
    /// Quote/settlement asset display precision for notional values.
    #[serde(default)]
    pub quote_decimals: Option<u8>,
    /// Optional exchange calendar and regular-session hours. When present, new
    /// orders and amends are rejected outside the session and the target
    /// reports `closed`/`CLOSED`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_hours: Option<MarketHoursSpec>,
}

/// Who submits an order mutation to the engine.
///
/// `Ledger` is the accepted single-writer path: the BFF writes an intent to
/// the ledger and the dispatcher performs the engine call. `Inline` is the
/// migration path that writes the engine from the BFF and then binds the
/// sequence. `Auto` chooses `Ledger` when the target has a ledger address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OrderEntryMode {
    #[default]
    Auto,
    Inline,
    Ledger,
}

impl OrderEntryMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Inline => "inline",
            Self::Ledger => "ledger",
        }
    }

    fn resolve(self, has_ledger: bool) -> Self {
        match self {
            Self::Auto if has_ledger => Self::Ledger,
            Self::Auto => Self::Inline,
            Self::Ledger if !has_ledger => Self::Inline,
            explicit => explicit,
        }
    }
}

fn default_engine_id() -> u64 {
    1
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// The gRPC client derives the transport port from the HTTP/member address;
/// accept either form in target config and normalize to `host:port`.
fn normalize_engine_addr(addr: &str) -> String {
    let addr = addr.trim().trim_end_matches('/');
    addr.strip_prefix("http://")
        .or_else(|| addr.strip_prefix("https://"))
        .unwrap_or(addr)
        .to_string()
}

/// Binance symbols are compact (`BTCUSDT`); the demo target ids are already
/// lowercase (`btcusdt`), but a label such as `BTC/USDT` also resolves.
fn normalize_symbol(symbol: &str) -> String {
    symbol
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// JSON file accepted by `--targets`: one entry per engine/symbol target.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetsFile {
    /// Monotonic catalog revision from the operator's LiveContract projection.
    /// The file content hash still decides whether to reload.
    #[serde(default)]
    pub catalog_revision: u64,
    pub targets: Vec<TargetSpec>,
}

/// One bounded (per-user or legacy all-user) state snapshot for an engine
/// target. Refreshed at most once per second per user/depth view.
#[derive(Clone)]
struct CachedState {
    fetched_at: Instant,
    /// Engine event cursor the snapshot was built from. Out-of-process
    /// dispatcher binds/cancels/amends advance it and invalidate the cache even
    /// inside the 1 s TTL.
    version: Option<EventId>,
    state: EngineState,
}

/// Serialized compact state response (`include_backends=false`) shared by
/// concurrent pollers behind one per-query async slot.
struct CachedStateJson {
    fetched_at: Instant,
    bytes: Bytes,
}

type StateJsonSlot = Arc<AsyncMutex<Option<CachedStateJson>>>;
type StateJsonCache = std::sync::Mutex<HashMap<(usize, Option<u64>), StateJsonSlot>>;

/// Serialized `wait_ms=0` event page shared by identical poll bursts.
struct CachedEventsJson {
    fetched_at: Instant,
    bytes: Bytes,
}

struct CachedBackends {
    fetched_at: Instant,
    token: String,
    state: BackendsState,
    bytes: Bytes,
}

struct CachedPollJson {
    fetched_at: Instant,
    bytes: Bytes,
}

type EventsJsonKey = (Option<(u64, u32)>, usize);
type EventsJsonSlot = Arc<AsyncMutex<Option<CachedEventsJson>>>;
type EventsJsonCache = std::sync::Mutex<HashMap<EventsJsonKey, EventsJsonSlot>>;

type StateFullJsonKey = (String, usize, Option<u64>);
type StateFullJsonSlot = Arc<AsyncMutex<Option<CachedPollJson>>>;
type StateFullJsonCache = std::sync::Mutex<HashMap<StateFullJsonKey, StateFullJsonSlot>>;

/// One shared full-book snapshot per engine target. All user views filter
/// this snapshot instead of issuing an engine read per user.
struct FullBookCache {
    fetched_at: Instant,
    version: Option<EventId>,
    orders: Arc<Vec<Order>>,
    stops: Arc<Vec<Order>>,
}

#[derive(Clone, Copy)]
enum StateBook {
    Orders,
    Stops,
}

fn default_wallet_transfer_ref() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis());
    format!(
        "ui-{now}-{}",
        NEXT_WALLET_REF.fetch_add(1, Ordering::Relaxed)
    )
}

/// Map a browser retry key to the perp ledger's u128 transfer id. The high bit
/// is reserved for spot external refs, so mask it off.
fn wallet_transfer_id(user: u64, target: &str, client_ref: &str) -> u128 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"matchengine-perp-wallet-v1");
    hasher.update(&user.to_le_bytes());
    hasher.update(target.as_bytes());
    hasher.update(client_ref.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest.as_bytes()[..16]);
    (u128::from_le_bytes(bytes) & !BRIDGE_REF_NAMESPACE).max(1)
}

/// One collateral account in the unified wallet. The perp and options ledgers
/// both bridge against the spot ledger's escrow, so spot is the hub for a
/// perp<->options route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferAccount {
    Spot,
    Perp,
    Options,
    Delivery,
}

impl TransferAccount {
    pub fn parse(value: &str) -> Result<Self, ApiError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "spot" => Ok(Self::Spot),
            "perp" | "perpetual" => Ok(Self::Perp),
            "options" | "option" => Ok(Self::Options),
            "delivery" => Ok(Self::Delivery),
            other => Err(ApiError::bad_request(format!(
                "unknown transfer account {other:?}; expected spot, perp, options or delivery"
            ))),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Spot => "spot",
            Self::Perp => "perp",
            Self::Options => "options",
            Self::Delivery => "delivery",
        }
    }
}

fn wallet_transfer_result(
    user_id: u64,
    client_transfer_id: String,
    from: TransferAccount,
    to: TransferAccount,
    legs: Vec<WalletTransferLeg>,
    message: String,
    resume: bool,
) -> WalletTransferResult {
    let state = if legs.iter().any(|leg| leg.state == "failed") {
        "failed"
    } else if !legs.is_empty() && legs.iter().all(|leg| leg.state == "complete") {
        "complete"
    } else {
        "pending"
    };
    let first = legs.first();
    let route = if matches!(
        (from, to),
        (TransferAccount::Perp, TransferAccount::Options)
            | (TransferAccount::Options, TransferAccount::Perp)
    ) {
        vec![
            from.as_str().to_string(),
            TransferAccount::Spot.as_str().to_string(),
            to.as_str().to_string(),
        ]
    } else {
        vec![from.as_str().to_string(), to.as_str().to_string()]
    };
    WalletTransferResult {
        schema_version: SCHEMA_VERSION,
        target: first.map(|leg| leg.target.clone()).unwrap_or_default(),
        user_id,
        transfer_id: first.map(|leg| leg.transfer_id.clone()).unwrap_or_default(),
        client_transfer_id,
        direction: first.map(|leg| leg.direction.clone()).unwrap_or_default(),
        asset: first.map(|leg| leg.asset).unwrap_or(0),
        state: state.to_string(),
        from: from.as_str().to_string(),
        to: to.as_str().to_string(),
        route,
        legs,
        message,
        resume,
    }
}

async fn wait_for_perp_state(
    perp: &PerpEnforcement,
    transfer_id: u128,
    initial: String,
) -> Result<String, ApiError> {
    let mut state = initial;
    if state == "complete" || state == "failed" {
        return Ok(state);
    }
    let deadline = Instant::now() + HUB_LEG_WAIT;
    loop {
        if Instant::now() >= deadline {
            return Ok(state);
        }
        tokio::time::sleep(HUB_LEG_POLL).await;
        if let Some(view) = perp.transfer(transfer_id).await? {
            state = view.state.as_str().to_string();
            if state == "complete" || state == "failed" {
                return Ok(state);
            }
        }
    }
}

async fn wait_for_options_state(
    options: &OptionsEnforcement,
    transfer_id: u128,
    initial: String,
) -> Result<String, ApiError> {
    let mut state = initial;
    if state == "complete" || state == "failed" {
        return Ok(state);
    }
    let deadline = Instant::now() + HUB_LEG_WAIT;
    loop {
        if Instant::now() >= deadline {
            return Ok(state);
        }
        tokio::time::sleep(HUB_LEG_POLL).await;
        if let Some(view) = options.transfer(transfer_id).await? {
            state = view.state.as_str().to_string();
            if state == "complete" || state == "failed" {
                return Ok(state);
            }
        }
    }
}

/// Decimal display precision derived from an exact 18-scale value.
fn fixed_decimal_places(value: Fixed) -> u8 {
    value
        .to_string()
        .split_once('.')
        .map_or(0, |(_, fraction)| fraction.len() as u8)
}

/// Canonical trading status for a BFF phase (#63h). The allowed trading
/// phases stay aligned with the BFF risk gate (`target_accepts_new_risk`).
pub(crate) fn trading_status_for_phase(phase: &str) -> &'static str {
    match phase.trim().to_ascii_lowercase().as_str() {
        "" | "trading" | "listed" | "ready" | "feed_pending" | "active" | "open" => "TRADING",
        "close_only" | "close-only" | "closeonly" => "CLOSE_ONLY",
        "settling" => "SETTLING",
        "expired" | "settled" | "delisted" => "EXPIRED",
        "closed" => "CLOSED",
        _ => "HALTED",
    }
}

/// Effective option trading status combining the replicated contract status,
/// LiveContract phase and expiry/cutoff timestamps.
pub(crate) fn option_trading_status(
    contract_status: Option<matchengine_options_ledger::types::ContractStatus>,
    phase: &str,
    expiry_ts: u64,
    last_trade_ts: Option<u64>,
    now_ms: u64,
) -> &'static str {
    use matchengine_options_ledger::types::ContractStatus;
    if let Some(status) = contract_status {
        match status {
            ContractStatus::Draft | ContractStatus::Listed | ContractStatus::ExpiryHalt => {
                return "HALTED";
            }
            ContractStatus::Settling => return "SETTLING",
            ContractStatus::Settled | ContractStatus::Delisted => return "EXPIRED",
            ContractStatus::CloseOnly => return "CLOSE_ONLY",
            ContractStatus::Trading => {}
        }
    }
    let phase_status = trading_status_for_phase(phase);
    match phase_status {
        "SETTLING" => return "SETTLING",
        "EXPIRED" => return "EXPIRED",
        "HALTED" => return "HALTED",
        "CLOSE_ONLY" => return "CLOSE_ONLY",
        _ => {}
    }
    if expiry_ts > 0 {
        if now_ms >= expiry_ts {
            return "EXPIRED";
        }
        if last_trade_ts.is_some_and(|last| now_ms >= last) {
            return "CLOSE_ONLY";
        }
    }
    "TRADING"
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

/// Effective delivery contract trading status combining the replicated
/// contract status, target phase and expiry timestamps.
pub(crate) fn delivery_trading_status(
    contract_status: Option<matchengine_delivery_ledger::types::DeliveryContractStatus>,
    phase: &str,
    expiry_ts: u64,
    last_trade_ts: Option<u64>,
    settlement_ts: Option<u64>,
    now_ms: u64,
) -> &'static str {
    use matchengine_delivery_ledger::types::DeliveryContractStatus;
    if let Some(status) = contract_status {
        match status {
            DeliveryContractStatus::Listed => return "HALTED",
            DeliveryContractStatus::CloseOnly => return "CLOSE_ONLY",
            DeliveryContractStatus::ExpiryHalt => return "HALTED",
            DeliveryContractStatus::Settling => return "SETTLING",
            DeliveryContractStatus::Settled | DeliveryContractStatus::Delisted => return "EXPIRED",
            DeliveryContractStatus::Trading => {}
        }
    }
    let phase_status = trading_status_for_phase(phase);
    match phase_status {
        "SETTLING" => return "SETTLING",
        "EXPIRED" => return "EXPIRED",
        "HALTED" => return "HALTED",
        "CLOSE_ONLY" => return "CLOSE_ONLY",
        _ => {}
    }
    if expiry_ts > 0 {
        if let Some(settlement) = settlement_ts
            && settlement > 0
            && now_ms >= settlement
            && now_ms >= expiry_ts
        {
            return "SETTLING";
        }
        if now_ms >= expiry_ts {
            return "EXPIRED";
        }
        if last_trade_ts.is_some_and(|last| last > 0 && now_ms >= last) {
            return "CLOSE_ONLY";
        }
    }
    "TRADING"
}

/// Normalize an option right (`call`/`put`/`c`/`p`) to the Binance side label.
fn option_side_label(right: &str) -> Option<String> {
    match right.trim().to_ascii_lowercase().as_str() {
        "call" | "c" => Some("CALL".to_string()),
        "put" | "p" => Some("PUT".to_string()),
        _ => None,
    }
}

fn default_ledger_target(id: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in id.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash.max(1)
}

/// One demo backend: a connection to a running engine node and the product
/// whose own orderbook that engine serves. Different targets/symbols are
/// separate processes/clusters, so an order sequence is only unique within a
/// target.
/// Durable order identity resolved for Binance trade history rows.
#[derive(Clone)]
pub(crate) struct HistoryOrderRef {
    pub user: u64,
    pub intent_id: u128,
    pub client_order_id: Option<String>,
    pub time: u64,
}

impl HistoryOrderRef {
    /// Walk back from the current ledger bindings. An earlier retained fill
    /// necessarily has its later amend events in the same contiguous window.
    pub(crate) fn include_prior_sequences(orders: &mut HashMap<u64, Self>, events: &[MatchEvent]) {
        for event in events.iter().rev() {
            if event.kind == MatchEventKind::Amended
                && let Some(previous) = event.previous_sequence
                && previous != event.order_sequence
                && let Some(order) = orders.get(&event.order_sequence).cloned()
            {
                orders.entry(previous).or_insert(order);
            }
        }
    }
}

/// Per-target cache of fills and amendment links for trade history. The engine retains a
/// bounded event window; scanning only its newest ~5k event tail dropped older
/// fills from `myTrades`/`userTrades` while orders were still listed. This
/// caches the fill events across the retained window and advances them with
/// the engine's event cursor, so the first history read scans once and later
/// reads are incremental.
#[derive(Default)]
struct TradeFillCache {
    initialized: bool,
    oldest: Option<EventId>,
    cursor: Option<EventId>,
    fills: Arc<Vec<MatchEvent>>,
}

pub struct EngineBackend {
    pub id: String,
    pub label: String,
    pub product: Product,
    /// LiveContract phase/revision/group projection from the target file.
    phase: String,
    /// Effective phase including the replicated ledger close-only gate. Phase
    /// readers use this cached value plus the market-hours session overlay;
    /// `refresh_effective_phase()` updates the ledger part.
    effective_phase: Mutex<EffectivePhase>,
    /// Optional regular-session calendar for spot symbols such as SPYI/USD.
    market_hours: Option<MarketCalendar>,
    chain_revision: u64,
    group: String,
    pub engine_id: u64,
    pub http_addr: String,
    pub ledger_target: u64,
    /// Resolved mutation path for this target (`Ledger` or `Inline`).
    order_entry: OrderEntryMode,
    /// BFF deadline for the dispatcher to bind a ledger mutation.
    order_wait: Duration,
    client: EngineGrpcClient,
    ledger: Option<LedgerEnforcement>,
    /// Perp ledger enforcement for a perpetual target. A spot target keeps
    /// this `None`; one BFF can carry both kinds of target.
    perp: Option<PerpEnforcement>,
    /// Options ledger/pricer handles for an option-contract target.
    options: Option<OptionsEnforcement>,
    /// Delivery ledger handles for an inverse delivery-futures target.
    delivery: Option<DeliveryEnforcement>,
    /// Delivery catalog metadata carried in the target file (used before a
    /// live ledger contract is fetched and for fallback catalog rows).
    delivery_contract: Option<u32>,
    delivery_target: Option<u64>,
    delivery_expiry_ts: Option<u64>,
    delivery_last_trade_ts: Option<u64>,
    delivery_settlement_ts: Option<u64>,
    delivery_contract_type: Option<String>,
    delivery_display_alias: Option<String>,
    delivery_multiplier: Option<String>,
    delivery_multiplier_fixed: Option<Fixed>,
    /// Underlying code or pair used for the Binance option symbol.
    options_underlying: String,
    /// Canonical API symbol derived from the target catalog terms. `None` on
    /// an older target file, which keeps the per-contract fallback.
    options_symbol: Option<String>,
    /// Catalog terms used to build the options chain without a chain REST read.
    options_expiry_ts: Option<u64>,
    options_strike: Option<String>,
    options_right: Option<String>,
    options_multiplier: Option<String>,
    options_last_trade_ts: Option<u64>,
    options_settlement_ts: Option<u64>,
    options_cutoff_time: Option<u64>,
    /// Symbol-level accuracy from the LiveContract billboard target file.
    price_decimals: Option<u8>,
    price_tick: Option<String>,
    quantity_decimals: Option<u8>,
    quantity_step: Option<String>,
    quote_decimals: Option<u8>,
    /// Optional market-data REST base for `/klines` history.
    market_data_addr: Option<String>,
    /// Symbol name expected by the market-data service (`/klines`).
    market_data_symbol: String,
    /// Leverage chosen when the demo submitted a perpetual order, keyed by
    /// that backend's sequence. The engine has no leverage field.
    ///
    /// Display metadata only: it feeds the desk's leverage tag and freeze
    /// estimate (`desk_orders`/`estimate_order_economics`). No ledger-mode
    /// risk, margin, reservation or correctness path reads this map; losing it
    /// on pod loss only drops an estimate from a read view.
    leverages: Mutex<HashMap<u64, u32>>,
    /// Per-user (or legacy all-user) snapshot per depth, shared by every client
    /// of this engine. Each entry is already bounded to the display page.
    state_cache: AsyncMutex<HashMap<(usize, Option<u64>), CachedState>>,
    /// Serialized compact state responses keyed by `(depth, user_id)` with a
    /// per-key async slot so poll bursts coalesce one response build.
    state_json_cache: StateJsonCache,
    /// Serialized event pages keyed by `(after, limit)` with a per-query slot.
    events_json_cache: EventsJsonCache,
    /// Coalesces concurrent engine `events_status` cursor checks so a burst of
    /// state pollers does not serialize behind one status RPC each.
    status_flight: crate::poll::SingleFlight<EventsStatus>,
    /// One shared full-book snapshot per target. Refreshed at most once per
    /// [`FULL_BOOK_CACHE_TTL`], regardless of client count.
    full_book_cache: AsyncMutex<Option<FullBookCache>>,
    /// Highest write log index this BFF observed. Reads from a follower wait
    /// for this index so the post-write refresh is not served from stale state.
    min_applied: AtomicU64,
    /// Incremental retained fill-event cache for trade history endpoints.
    trade_fills: AsyncMutex<TradeFillCache>,
    /// Cached replicated symbol configuration and fetch time.
    symbol_cache: AsyncMutex<Option<(Instant, SymbolConfig)>>,
}

impl EngineBackend {
    #[cfg(test)]
    fn new(target: TargetSpec) -> Self {
        Self::new_with_config(
            target,
            OrderEntryMode::Auto,
            Duration::from_millis(DEFAULT_ORDER_WAIT_MS),
        )
    }

    #[cfg(test)]
    fn new_with_config(
        target: TargetSpec,
        default_mode: OrderEntryMode,
        order_wait: Duration,
    ) -> Self {
        let mut options_clients = HashMap::new();
        Self::new_with_config_and_clients(
            target,
            default_mode,
            order_wait,
            &mut options_clients,
            LatencyMetrics::shared(),
        )
    }

    fn new_with_config_and_clients(
        target: TargetSpec,
        default_mode: OrderEntryMode,
        order_wait: Duration,
        options_clients: &mut HashMap<
            String,
            matchengine_options_ledger::client::OptionLedgerClient,
        >,
        latency: Arc<LatencyMetrics>,
    ) -> Self {
        let engine = normalize_engine_addr(&target.engine);
        // Startup/reload validates marketHours; keep a defensive parse here so
        // a malformed hand-written target file cannot make a closed market
        // look continuously open.
        let market_hours = match MarketCalendar::from_option(target.market_hours.clone()) {
            Ok(calendar) => calendar,
            Err(error) => {
                eprintln!(
                    "order system: target {} invalid marketHours: {error}",
                    target.id
                );
                None
            }
        };
        // When the renderer supplies the full Raft member set, enable
        // leader discovery so a dead target pod fails over to the current
        // leader instead of blocking order entry. Otherwise keep the original
        // single-target behaviour for hand-written target files.
        let ledger_target = target
            .ledger_target
            .unwrap_or_else(|| default_ledger_target(&target.id));
        let ledger = if target.product == Product::Spot {
            if target.ledger_shards.is_empty() {
                target.ledger_addr.map(|addr| {
                    LedgerEnforcement::new(&addr, ledger_target, target.engine_id)
                        .expect("ledger endpoint address is valid")
                        .with_latency(latency.clone())
                })
            } else {
                Some(
                    LedgerEnforcement::new_routed(
                        &target.ledger_shards,
                        ledger_target,
                        target.engine_id,
                    )
                    .expect("ledger shard endpoints are valid")
                    .with_latency(latency.clone()),
                )
            }
        } else {
            None
        };
        let perp = if target.product == Product::Perpetual {
            let perp_target = target.perp_target.unwrap_or(ledger_target);
            let instrument = target.perp_instrument.unwrap_or(1);
            if target.perp_ledger_shards.is_empty() {
                target.perp_ledger_addr.as_deref().map(|addr| {
                    PerpEnforcement::new(
                        addr,
                        target.perp_mark_addr.as_deref(),
                        perp_target,
                        instrument,
                        target.engine_id,
                    )
                    .expect("perp ledger endpoint address is valid")
                })
            } else {
                Some(
                    PerpEnforcement::new_routed(
                        &target.perp_ledger_shards,
                        target.perp_mark_addr.as_deref(),
                        perp_target,
                        instrument,
                        target.engine_id,
                    )
                    .expect("perp ledger shard endpoints are valid"),
                )
            }
        } else {
            None
        };
        let options = if target.product == Product::Options {
            target.options_ledger_addr.as_deref().map(|addr| {
                let options_target = target.options_target.unwrap_or(ledger_target);
                let contract = target.options_contract.unwrap_or(1);
                let client = options_clients
                    .entry(addr.to_string())
                    .or_insert_with(|| {
                        crate::grpc_runtime::enter(|| {
                            matchengine_options_ledger::client::OptionLedgerClient::connect_lazy_uri(
                                addr,
                            )
                        })
                        .expect("options ledger endpoint address is valid")
                    })
                    .clone();
                OptionsEnforcement::new_with_client(
                    addr,
                    client,
                    target.options_pricer_addr.as_deref(),
                    options_target,
                    contract,
                    target.phase.clone(),
                )
                .expect("options ledger/pricer endpoint address is valid")
            })
        } else {
            None
        };
        let delivery = if target.product == Product::Delivery {
            let delivery_target = target.delivery_target.unwrap_or(ledger_target);
            let contract = target.delivery_contract.unwrap_or(1);
            if target.delivery_ledger_shards.is_empty() {
                target.delivery_ledger_addr.as_deref().map(|addr| {
                    DeliveryEnforcement::new(
                        addr,
                        target.delivery_mark_addr.as_deref(),
                        delivery_target,
                        contract,
                        target.engine_id,
                    )
                    .expect("delivery ledger endpoint address is valid")
                })
            } else {
                Some(
                    DeliveryEnforcement::new_routed(
                        &target.delivery_ledger_shards,
                        target.delivery_mark_addr.as_deref(),
                        delivery_target,
                        contract,
                        target.engine_id,
                    )
                    .expect("delivery ledger shard endpoints are valid"),
                )
            }
        } else {
            None
        };
        let delivery_contract = target.delivery_contract;
        let delivery_target = target.delivery_target;
        let delivery_expiry_ts = target.delivery_expiry_ts;
        let delivery_last_trade_ts = target.delivery_last_trade_ts;
        let delivery_settlement_ts = target.delivery_settlement_ts;
        let delivery_contract_type = target.delivery_contract_type.clone();
        let delivery_display_alias = target.delivery_display_alias.clone();
        let delivery_multiplier = target.delivery_multiplier.clone();
        let delivery_multiplier_fixed = delivery_multiplier
            .as_deref()
            .and_then(|value| value.trim().parse::<Fixed>().ok())
            .filter(|value| *value > Fixed::ZERO);
        let options_underlying = target
            .options_underlying
            .clone()
            .unwrap_or_else(|| target.id.clone());
        let options_symbol = target.options_expiry_ts.and_then(|expiry_ts| {
            let strike = target.options_strike.as_deref()?.parse::<Fixed>().ok()?;
            let right = match target
                .options_right
                .as_deref()?
                .to_ascii_lowercase()
                .as_str()
            {
                "call" | "c" => matchengine_options_ledger::types::OptionRight::Call,
                "put" | "p" => matchengine_options_ledger::types::OptionRight::Put,
                _ => return None,
            };
            Some(crate::options_flow::option_symbol_parts(
                &options_underlying,
                expiry_ts,
                strike,
                right,
            ))
        });
        let options_expiry_ts = target.options_expiry_ts;
        let options_strike = target.options_strike.clone();
        let options_right = target.options_right.clone();
        let options_multiplier = target.options_multiplier.clone();
        let options_last_trade_ts = target.options_last_trade_ts;
        let options_settlement_ts = target.options_settlement_ts;
        let options_cutoff_time = target.options_cutoff_time;
        let price_decimals = target.price_decimals;
        let price_tick = target.price_tick.clone();
        let quantity_decimals = target.quantity_decimals;
        let quantity_step = target.quantity_step.clone();
        let quote_decimals = target.quote_decimals;
        let market_data_addr = target.market_data_addr.clone();
        let market_data_symbol = target
            .market_data_symbol
            .clone()
            .unwrap_or_else(|| target.id.clone());
        let order_entry = if options.is_some() {
            OrderEntryMode::Ledger
        } else {
            target
                .order_entry
                .unwrap_or(default_mode)
                .resolve(ledger.is_some() || perp.is_some() || delivery.is_some())
        };
        let members: Vec<(u64, String)> = target
            .engine_members
            .into_iter()
            .map(|member| (member.node_id, normalize_engine_addr(&member.addr)))
            .collect();
        let client = EngineGrpcClient::new(target.engine_id, engine.clone(), members)
            .with_latency(latency.clone());
        let label = if target.label.trim().is_empty() {
            target.id.clone()
        } else {
            target.label
        };
        let configured_phase = target.phase.clone();
        Self {
            id: target.id,
            label,
            product: target.product,
            phase: target.phase,
            effective_phase: Mutex::new(EffectivePhase {
                phase: configured_phase,
                checked_at: None,
            }),
            market_hours,
            chain_revision: target.chain_revision,
            group: target.group,
            engine_id: target.engine_id,
            http_addr: target.engine,
            ledger_target,
            order_entry,
            order_wait,
            client,
            ledger,
            perp,
            options,
            delivery,
            delivery_contract,
            delivery_target,
            delivery_expiry_ts,
            delivery_last_trade_ts,
            delivery_settlement_ts,
            delivery_contract_type,
            delivery_display_alias,
            delivery_multiplier,
            delivery_multiplier_fixed,
            options_underlying,
            options_symbol,
            options_expiry_ts,
            options_strike,
            options_right,
            options_multiplier,
            options_last_trade_ts,
            options_settlement_ts,
            options_cutoff_time,
            price_decimals,
            price_tick,
            quantity_decimals,
            quantity_step,
            quote_decimals,
            market_data_addr,
            market_data_symbol,
            leverages: Mutex::new(HashMap::new()),
            state_cache: AsyncMutex::new(HashMap::new()),
            state_json_cache: std::sync::Mutex::new(HashMap::new()),
            events_json_cache: std::sync::Mutex::new(HashMap::new()),
            status_flight: crate::poll::SingleFlight::new(),
            full_book_cache: AsyncMutex::new(None),
            min_applied: AtomicU64::new(0),
            trade_fills: AsyncMutex::new(TradeFillCache::default()),
            symbol_cache: AsyncMutex::new(None),
        }
    }

    /// Public target id. Options targets use the Binance-style contract
    /// symbol; the synthetic per-contract target id stays internal to the BFF.
    pub fn public_id(&self) -> String {
        if self.product == Product::Options {
            self.options_symbol
                .clone()
                .unwrap_or_else(|| self.id.clone())
        } else {
            self.id.clone()
        }
    }

    /// Canonical public API symbol shared by backends, state, exchangeInfo
    /// and `/options/v1` projections (#63g). Spot/perp use the uppercase
    /// Binance symbol; options use the catalog `QQQ-YYMMDD-STRIKE-C|P` symbol.
    pub fn public_symbol(&self) -> String {
        if self.product == Product::Options {
            self.public_id()
        } else {
            self.id.to_ascii_uppercase()
        }
    }

    /// Internal target id (the lowercase engine/feed identifier). Unlike
    /// `public_id`, this stays the raw target name for option contracts.
    pub fn target_id(&self) -> &str {
        &self.id
    }

    /// Display label. An options contract shows its public symbol instead of
    /// the control-plane series name, which carries the internal target id.
    pub fn public_label(&self) -> String {
        if self.product == Product::Options {
            self.options_symbol
                .clone()
                .unwrap_or_else(|| self.label.clone())
        } else {
            self.label.clone()
        }
    }

    fn effective_phase(&self) -> String {
        self.effective_phase_at(now_ms())
    }

    fn effective_phase_at(&self, now_ms: u64) -> String {
        let phase = self
            .effective_phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .phase
            .clone();
        if !phase_allows_trading(&phase) {
            return phase;
        }
        if self
            .market_hours
            .as_ref()
            .is_some_and(|calendar| !calendar.is_open(now_ms))
        {
            return "closed".to_string();
        }
        phase
    }

    fn market_hours_view(&self, now_ms: u64) -> Option<MarketHoursView> {
        self.market_hours
            .as_ref()
            .map(|calendar| calendar.view(now_ms))
    }

    /// Gate new risk (place/amend) while the regular session is closed. The
    /// BFF owns the calendar; the matching engine never reads a clock.
    fn ensure_market_open(&self) -> Result<(), ApiError> {
        let Some(calendar) = self.market_hours.as_ref() else {
            return Ok(());
        };
        let view = calendar.view(now_ms());
        if view.is_open() {
            return Ok(());
        }
        Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "target_closed",
            format!(
                "market is closed ({}; next open at {})",
                view.session_phase, view.next_open_ts
            ),
        ))
    }

    /// True when this target has a ledger gate whose cached phase is older
    /// than the TTL (or was never probed).
    fn phase_needs_refresh(&self) -> bool {
        if self.ledger.is_none()
            && self.perp.is_none()
            && self.options.is_none()
            && self.delivery.is_none()
        {
            return false;
        }
        let guard = self
            .effective_phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .checked_at
            .is_none_or(|at| at.elapsed() >= LEDGER_PHASE_TTL)
    }

    /// Refreshes the effective lifecycle phase from the replicated ledger
    /// close-only gate. Only ledger-enforced targets (spot) have a gate; the
    /// configured LiveContract phase is kept when the gate is open. A closed
    /// gate always reports `close_only`; an unreachable/unreadable gate reports
    /// `unavailable` so the BFF never advertises `trading` when admission is
    /// not verified. TTL caching keeps these reads off the hot path.
    async fn refresh_effective_phase(&self, force: bool) {
        if self.ledger.is_none()
            && self.perp.is_none()
            && self.options.is_none()
            && self.delivery.is_none()
        {
            return;
        }
        if !force {
            let guard = self
                .effective_phase
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard
                .checked_at
                .is_some_and(|at| at.elapsed() < LEDGER_PHASE_TTL)
            {
                return;
            }
        }
        let phase = if let Some(ledger) = self.ledger.as_ref() {
            match tokio::time::timeout(LEDGER_PHASE_PROBE_TIMEOUT, ledger.target_status()).await {
                Ok(Ok(Some(status))) if status.close_only => "close_only".to_string(),
                Ok(Ok(_)) => self.phase.clone(),
                // An older ledger without the read RPC keeps the static catalog
                // phase; upgrade the ledger before relying on gate-aware phases.
                Ok(Err(LedgerClientError::Status(status)))
                    if status.code() == tonic::Code::Unimplemented =>
                {
                    self.phase.clone()
                }
                _ => "unavailable".to_string(),
            }
        } else if let Some(perp) = self.perp.as_ref() {
            match tokio::time::timeout(LEDGER_PHASE_PROBE_TIMEOUT, perp.target_close_only()).await {
                Ok(Ok(Some(true))) => "close_only".to_string(),
                Ok(Ok(_)) => self.phase.clone(),
                Ok(Err(tonic::Code::Unimplemented)) => self.phase.clone(),
                _ => "unavailable".to_string(),
            }
        } else if let Some(options) = self.options.as_ref() {
            match tokio::time::timeout(LEDGER_PHASE_PROBE_TIMEOUT, options.target_close_only())
                .await
            {
                Ok(Ok(Some(true))) => "close_only".to_string(),
                Ok(Ok(_)) => self.phase.clone(),
                Ok(Err(tonic::Code::Unimplemented)) => self.phase.clone(),
                _ => "unavailable".to_string(),
            }
        } else if let Some(delivery) = self.delivery.as_ref() {
            match tokio::time::timeout(LEDGER_PHASE_PROBE_TIMEOUT, delivery.target_close_only())
                .await
            {
                Ok(Ok(Some(true))) => "close_only".to_string(),
                Ok(Ok(_)) => self.phase.clone(),
                Ok(Err(tonic::Code::Unimplemented)) => self.phase.clone(),
                _ => "unavailable".to_string(),
            }
        } else {
            self.phase.clone()
        };
        let mut guard = self
            .effective_phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.phase = phase;
        guard.checked_at = Some(Instant::now());
    }

    pub fn info(&self) -> BackendInfo {
        let is_options = self.product == Product::Options;
        let (underlying, underlying_code, expiry_date, strike_price, option_side) = if is_options {
            (
                Some(crate::options_flow::api_underlying(
                    &self.options_underlying,
                )),
                Some(crate::options_flow::underlying_base(
                    &self.options_underlying,
                )),
                self.options_expiry_ts,
                self.options_strike.clone(),
                self.options_right.as_deref().and_then(option_side_label),
            )
        } else {
            (None, None, None, None, None)
        };
        let now = now_ms();
        let market_hours = self.market_hours_view(now);
        let mut info = BackendInfo {
            id: self.public_id(),
            symbol: self.public_symbol(),
            target_id: self.id.clone(),
            contract_id: self.options.as_ref().map(OptionsEnforcement::contract_id),
            label: self.public_label(),
            product: self.product,
            engine_id: self.engine_id,
            http_addr: self.http_addr.clone(),
            ledger_target: self.ledger_target,
            perp_ledger: self.perp.is_some(),
            perp_instrument: self.perp.as_ref().map(PerpEnforcement::instrument_id),
            perp_target: self.perp.as_ref().map(PerpEnforcement::target),
            delivery_ledger: self.delivery.is_some(),
            delivery_contract: self
                .delivery
                .as_ref()
                .map(DeliveryEnforcement::contract_id)
                .or(self.delivery_contract),
            delivery_target: self
                .delivery
                .as_ref()
                .map(DeliveryEnforcement::target)
                .or(self.delivery_target),
            delivery_expiry_ts: self.delivery_expiry_ts,
            delivery_last_trade_ts: self.delivery_last_trade_ts,
            delivery_settlement_ts: self.delivery_settlement_ts,
            delivery_contract_type: self.delivery_contract_type.clone(),
            delivery_display_alias: self.delivery_display_alias.clone(),
            delivery_multiplier: self.delivery_multiplier.clone(),
            options_ledger: self.options.is_some(),
            options_contract: self.options.as_ref().map(OptionsEnforcement::contract_id),
            options_target: self.options.as_ref().map(OptionsEnforcement::target),
            options_pricer: self
                .options
                .as_ref()
                .is_some_and(|options| options.pricer().is_some()),
            options_underlying: self.options_underlying.clone(),
            options_symbol: self.options_symbol.clone(),
            options_expiry_ts: self.options_expiry_ts,
            options_strike: self.options_strike.clone(),
            options_right: self.options_right.clone(),
            price_decimals: self.price_decimals,
            price_tick: self.price_tick.clone(),
            quantity_decimals: self.quantity_decimals,
            quantity_step: self.quantity_step.clone(),
            quote_decimals: self.quote_decimals,
            phase: self.effective_phase_at(now),
            market_hours,
            chain_revision: self.chain_revision,
            group: self.group.clone(),
            market_data: self.market_data_addr.is_some(),
            market_data_symbol: self.market_data_symbol.clone(),
            order_entry: self.order_entry,
            order_wait_ms: self.order_wait.as_millis() as u64,
            underlying,
            underlying_code,
            expiry_date,
            strike_price,
            option_side,
            multiplier: self.options_multiplier.clone(),
            last_trade_ts: self.options_last_trade_ts,
            settlement_ts: self.options_settlement_ts,
            cutoff_time: self.options_cutoff_time,
            trading_status: String::new(),
            canonical_step_size: None,
            canonical_market_data_symbol: String::new(),
            canonical_price_decimals: None,
            canonical_price_tick: None,
            canonical_quantity_decimals: None,
            canonical_quantity_step: None,
            canonical_quote_decimals: None,
        };
        info.trading_status = trading_status_for_phase(&info.phase).to_string();
        if is_options {
            let contract_status = self
                .options
                .as_ref()
                .and_then(OptionsEnforcement::cached_status);
            info.trading_status = option_trading_status(
                contract_status,
                &info.phase,
                info.expiry_date.unwrap_or(0),
                info.last_trade_ts,
                now_ms(),
            )
            .to_string();
        }
        if self.product == Product::Delivery {
            let contract_status = self
                .delivery
                .as_ref()
                .and_then(DeliveryEnforcement::cached_status);
            info.trading_status = delivery_trading_status(
                contract_status,
                &info.phase,
                info.delivery_expiry_ts.unwrap_or(0),
                info.delivery_last_trade_ts,
                info.delivery_settlement_ts,
                now_ms(),
            )
            .to_string();
        }
        info.sync_canonical();
        info
    }

    /// Backend projection with effective precision/terms filled from the
    /// replicated symbol config (spot/perp) or contract spec (options), and
    /// with the option lifecycle status resolved from the replicated contract
    /// status (#63g/#64b).
    pub async fn info_resolved(&self) -> BackendInfo {
        let spec = match (self.product, self.options.as_ref()) {
            (Product::Options, Some(options)) => options.contract().await.ok(),
            _ => None,
        };
        let mut info = self.info_resolved_with_spec(spec.as_ref()).await;
        if self.product == Product::Delivery
            && let Some(delivery) = self.delivery.as_ref()
        {
            let contract =
                tokio::time::timeout(Duration::from_millis(750), delivery.contract()).await;
            if let Ok(Ok(Some(contract))) = contract {
                info.apply_delivery_contract(&contract);
            }
        }
        info.sync_canonical();
        info
    }

    /// Resolved projection using a caller-supplied contract spec (one
    /// ledger-wide `contracts()` snapshot for the catalog surfaces).
    pub(crate) async fn info_resolved_with_spec(
        &self,
        spec: Option<&OptionContractSpec>,
    ) -> BackendInfo {
        let mut info = self.info();
        match self.product {
            Product::Options => {
                let needs_contract = info.canonical_price_tick.is_none()
                    || info.canonical_quantity_step.is_none()
                    || info.canonical_quote_decimals.is_none()
                    || info.expiry_date.is_none()
                    || info.strike_price.is_none()
                    || info.option_side.is_none()
                    || info.options_symbol.is_none()
                    || info.contract_id.is_none()
                    || info.multiplier.is_none()
                    || info.last_trade_ts.is_none()
                    || info.settlement_ts.is_none()
                    || info.cutoff_time.is_none();
                if let Some(spec) = spec {
                    if needs_contract {
                        let symbol =
                            crate::options_flow::option_api_symbol(&self.options_underlying, spec);
                        info.symbol = symbol.clone();
                        info.options_symbol = Some(symbol);
                        info.contract_id = Some(spec.contract_id);
                        info.options_contract = Some(spec.contract_id);
                        info.expiry_date = Some(spec.expiry_ts);
                        info.options_expiry_ts = Some(spec.expiry_ts);
                        info.strike_price = Some(spec.strike.to_string());
                        info.options_strike = Some(spec.strike.to_string());
                        info.option_side = Some(
                            match spec.right {
                                matchengine_options_ledger::types::OptionRight::Call => "CALL",
                                matchengine_options_ledger::types::OptionRight::Put => "PUT",
                            }
                            .to_string(),
                        );
                        info.underlying = Some(crate::options_flow::api_underlying(
                            &self.options_underlying,
                        ));
                        info.underlying_code = Some(crate::options_flow::underlying_base(
                            &self.options_underlying,
                        ));
                        info.multiplier
                            .get_or_insert_with(|| spec.contract_multiplier.to_string());
                        info.last_trade_ts = Some(spec.last_trade_ts);
                        info.settlement_ts = Some(spec.settlement_ts);
                        info.cutoff_time.get_or_insert(spec.last_trade_ts);
                        info.price_tick = Some(spec.price_tick.to_string());
                        info.price_decimals = Some(fixed_decimal_places(spec.price_tick));
                        info.quantity_step = Some(spec.qty_step.to_string());
                        info.quantity_decimals = Some(fixed_decimal_places(spec.qty_step));
                        info.quote_decimals = info.quote_decimals.or(Some(2));
                    }
                    // Always resolve the status from the replicated contract
                    // status, even when the target file already carried all
                    // terms (#64b).
                    info.trading_status = option_trading_status(
                        Some(spec.status),
                        &info.phase,
                        spec.expiry_ts,
                        Some(spec.last_trade_ts),
                        now_ms(),
                    )
                    .to_string();
                }
            }
            Product::Spot | Product::Perpetual => {
                if let Ok(config) = self.symbol_config().await {
                    if info.price_decimals.is_none() {
                        info.price_decimals = Some(config.price_decimals);
                    }
                    if info.price_tick.is_none() {
                        info.price_tick = Some(config.price_tick.to_string());
                    }
                    if info.quantity_decimals.is_none() {
                        info.quantity_decimals = Some(fixed_decimal_places(config.base_lot));
                    }
                    if info.quantity_step.is_none() {
                        info.quantity_step = Some(config.base_lot.to_string());
                    }
                    if info.quote_decimals.is_none() {
                        info.quote_decimals = Some(config.quote_asset.decimals);
                    }
                    info.sync_canonical();
                }
            }
            Product::Delivery => {}
        }
        info.sync_canonical();
        info
    }

    /// Replicated symbol configuration used by the Binance `exchangeInfo`
    /// and the order filters.
    pub(crate) async fn symbol_config(&self) -> Result<SymbolConfig, ApiError> {
        self.symbol_config_cached().await
    }

    /// Cached replicated symbol configuration. The lock is held across the
    /// fetch so concurrent cold callers coalesce into one engine read; a
    /// failed read is never cached. `ConfigureSymbol` clears the entry.
    async fn symbol_config_cached(&self) -> Result<SymbolConfig, ApiError> {
        let mut cache = self.symbol_cache.lock().await;
        if let Some((fetched_at, config)) = cache.as_ref()
            && fetched_at.elapsed() < SYMBOL_CONFIG_CACHE_TTL
        {
            return Ok(config.clone());
        }
        let config: SymbolConfig = self.read_json("symbol_config").await?;
        *cache = Some((Instant::now(), config.clone()));
        Ok(config)
    }

    pub(crate) fn options(&self) -> Option<&OptionsEnforcement> {
        self.options.as_ref()
    }

    pub(crate) fn perp(&self) -> Option<&PerpEnforcement> {
        self.perp.as_ref()
    }

    pub(crate) fn delivery(&self) -> Option<&DeliveryEnforcement> {
        self.delivery.as_ref()
    }

    pub(crate) fn delivery_display_alias(&self) -> Option<&str> {
        self.delivery_display_alias.as_deref()
    }

    pub(crate) fn options_required(&self) -> Result<&OptionsEnforcement, ApiError> {
        self.options.as_ref().ok_or_else(|| {
            ApiError::bad_request(format!("target {} is not an options target", self.id))
        })
    }

    /// Generic demo mutations must not bypass the options ledger. Options
    /// orders, cancels and amends use `/options/v1` or `/eapi/v1`, which
    /// reserve premium/IM first.
    fn reject_options_mutation(&self) -> Result<(), ApiError> {
        if self.options.is_some() {
            return Err(ApiError::bad_request(format!(
                "target {} is an options target; use /options/v1 or /eapi/v1",
                self.id
            )));
        }
        Ok(())
    }

    pub(crate) fn options_underlying(&self) -> &str {
        &self.options_underlying
    }

    pub(crate) fn market_data_addr(&self) -> Option<&str> {
        self.market_data_addr.as_deref()
    }

    pub(crate) fn market_data_symbol(&self) -> &str {
        &self.market_data_symbol
    }

    pub(crate) fn engine_client(&self) -> &EngineGrpcClient {
        &self.client
    }

    pub(crate) async fn ledger_view_by_sequence(
        &self,
        sequence: u64,
    ) -> Result<Option<OrderView>, ApiError> {
        let ledger = self.ledger.as_ref().ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "ledger_not_enabled",
                "ledger enforcement is not enabled for this target",
            )
        })?;
        ledger.view_by_sequence(sequence).await
    }

    pub(crate) fn ledger_intent_id_for(&self, user: u64, client_order_id: &str) -> Option<u128> {
        let id = self
            .ledger
            .as_ref()
            .map(|ledger| ledger.intent_id_for(user, client_order_id))
            .unwrap_or(0);
        (id != 0).then_some(id)
    }

    /// Product-neutral projection of a durable intent for the Binance-shaped
    /// exchange routes (spot ledger or perp ledger).
    pub(crate) async fn exchange_summary_by_sequence(
        &self,
        sequence: u64,
    ) -> Result<Option<ExchangeOrderSummary>, ApiError> {
        if let Some(perp) = &self.perp {
            return Ok(perp
                .order_for_sequence(sequence)
                .await?
                .map(|view| Self::summary_from_perp_view(&view)));
        }
        if let Some(delivery) = &self.delivery {
            return Ok(delivery
                .order_for_sequence(sequence)
                .await?
                .map(|view| Self::summary_from_perp_view(&view)));
        }
        let Some(ledger) = &self.ledger else {
            return Ok(None);
        };
        Ok(ledger.view_by_sequence(sequence).await?.map(|view| {
            let order = view.order;
            let state = order.state.as_str().to_string();
            let status =
                lifecycle_status(&state, order.cancel_pending, order.pending_amend.is_some());
            ExchangeOrderSummary {
                intent_id: order.id,
                user: order.user,
                created_seq: order.created_seq,
                engine_sequence: order.engine_sequence,
                price: order.price,
                volume: order.volume,
                filled_volume: order.filled_volume,
                status,
                client_order_id: view.client_order_id.clone(),
                engine_order: order.engine_order,
                side_buy: matches!(order.side, matchengine_ledger::types::OrderSide::Buy),
                leverage: None,
                reduce_only: false,
            }
        }))
    }

    pub(crate) async fn exchange_summary_by_intent(
        &self,
        intent_id: u128,
    ) -> Result<Option<ExchangeOrderSummary>, ApiError> {
        if let Some(perp) = &self.perp {
            return Ok(perp
                .order(intent_id)
                .await?
                .map(|view| Self::summary_from_perp_view(&view)));
        }
        if let Some(delivery) = &self.delivery {
            return Ok(delivery
                .order(intent_id)
                .await?
                .map(|view| Self::summary_from_perp_view(&view)));
        }
        let Some(ledger) = &self.ledger else {
            return Ok(None);
        };
        Ok(ledger.order(intent_id).await?.map(|view| {
            let order = view.order;
            let state = order.state.as_str().to_string();
            let status =
                lifecycle_status(&state, order.cancel_pending, order.pending_amend.is_some());
            ExchangeOrderSummary {
                intent_id: order.id,
                user: order.user,
                created_seq: order.created_seq,
                engine_sequence: order.engine_sequence,
                price: order.price,
                volume: order.volume,
                filled_volume: order.filled_volume,
                status,
                client_order_id: view.client_order_id.clone(),
                engine_order: order.engine_order,
                side_buy: matches!(order.side, matchengine_ledger::types::OrderSide::Buy),
                leverage: None,
                reduce_only: false,
            }
        }))
    }

    pub(crate) async fn exchange_summary_by_client_id(
        &self,
        user: u64,
        client_order_id: &str,
    ) -> Result<Option<ExchangeOrderSummary>, ApiError> {
        if let Some(perp) = &self.perp {
            return Ok(perp
                .find_by_client_key(user, client_order_id)
                .await?
                .map(|view| Self::summary_from_perp_view(&view)));
        }
        if let Some(delivery) = &self.delivery {
            return Ok(delivery
                .find_by_client_key(user, client_order_id)
                .await?
                .map(|view| Self::summary_from_perp_view(&view)));
        }
        let Some(intent_id) = self.ledger_intent_id_for(user, client_order_id) else {
            return Ok(None);
        };
        self.exchange_summary_by_intent(intent_id).await
    }

    fn summary_from_ledger_view(view: &OrderView) -> ExchangeOrderSummary {
        let order = &view.order;
        let state = order.state.as_str().to_string();
        let status = lifecycle_status(&state, order.cancel_pending, order.pending_amend.is_some());
        ExchangeOrderSummary {
            intent_id: order.id,
            user: order.user,
            created_seq: order.created_seq,
            engine_sequence: order.engine_sequence,
            price: order.price,
            volume: order.volume,
            filled_volume: order.filled_volume,
            status,
            client_order_id: view.client_order_id.clone(),
            engine_order: order.engine_order,
            side_buy: matches!(order.side, matchengine_ledger::types::OrderSide::Buy),
            leverage: None,
            reduce_only: false,
        }
    }

    fn summary_from_perp_view(
        view: &matchengine_perp_ledger::types::OrderView,
    ) -> ExchangeOrderSummary {
        let order = &view.order;
        let state = order.state.as_str().to_string();
        let status = lifecycle_status(&state, order.cancel_pending, order.pending_amend.is_some());
        ExchangeOrderSummary {
            intent_id: order.id,
            user: order.user,
            created_seq: order.created_seq,
            engine_sequence: order.engine_sequence,
            price: order.price,
            volume: order.volume,
            filled_volume: order.filled_volume,
            status,
            client_order_id: view.client_order_id.clone(),
            engine_order: order.engine_order,
            side_buy: matches!(order.side, matchengine_perp_ledger::types::OrderSide::Buy),
            leverage: (order.leverage != 0).then_some(order.leverage),
            reduce_only: order.reduce_only,
        }
    }

    /// Map the user's retained ledger/perp orders by current engine sequence.
    /// Returns `None` for inline targets without a ledger (those fall back to
    /// resolving each fill sequence directly).
    pub(crate) async fn history_order_refs(
        &self,
        user: u64,
    ) -> Result<Option<HashMap<u64, HistoryOrderRef>>, ApiError> {
        let mut refs = HashMap::new();
        if let Some(perp) = &self.perp {
            let mut before = u64::MAX;
            for _ in 0..20 {
                let views = perp.orders_for_user(user, before, 1_000).await?;
                let page_len = views.len();
                let mut last_created = None;
                for view in &views {
                    let order = &view.order;
                    if order.user != user {
                        continue;
                    }
                    if let Some(sequence) = order.engine_sequence {
                        refs.insert(
                            sequence,
                            HistoryOrderRef {
                                user: order.user,
                                intent_id: order.id,
                                client_order_id: view.client_order_id.clone(),
                                time: order.engine_order.timestamp,
                            },
                        );
                    }
                    last_created = Some(order.created_seq);
                }
                if page_len < 1_000 {
                    break;
                }
                let Some(next) = last_created else {
                    break;
                };
                if next == before {
                    break;
                }
                before = next;
            }
            return Ok(Some(refs));
        }
        if let Some(delivery) = &self.delivery {
            let mut before = u64::MAX;
            for _ in 0..20 {
                let views = delivery.orders_for_user(user, before, 1_000).await?;
                let page_len = views.len();
                let mut last_created = None;
                for view in &views {
                    let order = &view.order;
                    if order.user != user {
                        continue;
                    }
                    if let Some(sequence) = order.engine_sequence {
                        refs.insert(
                            sequence,
                            HistoryOrderRef {
                                user: order.user,
                                intent_id: order.id,
                                client_order_id: view.client_order_id.clone(),
                                time: order.engine_order.timestamp,
                            },
                        );
                    }
                    last_created = Some(order.created_seq);
                }
                if page_len < 1_000 {
                    break;
                }
                let Some(next) = last_created else {
                    break;
                };
                if next == before {
                    break;
                }
                before = next;
            }
            return Ok(Some(refs));
        }
        let Some(ledger) = &self.ledger else {
            return Ok(None);
        };
        for view in ledger.orders_for_user(user).await? {
            let order = &view.order;
            if order.user != user {
                continue;
            }
            if let Some(sequence) = order.engine_sequence {
                refs.insert(
                    sequence,
                    HistoryOrderRef {
                        user: order.user,
                        intent_id: order.id,
                        client_order_id: view.client_order_id.clone(),
                        time: order.engine_order.timestamp,
                    },
                );
            }
        }
        Ok(Some(refs))
    }

    /// Fill events across the engine's retained event window, cached per
    /// target and advanced incrementally from the last scanned cursor.
    pub(crate) async fn trade_fill_events(&self) -> Result<Arc<Vec<MatchEvent>>, ApiError> {
        let status = self.shared_events_status().await?;
        let mut cache = self.trade_fills.lock().await;
        if !cache.initialized {
            cache.initialized = true;
            cache.oldest = status.oldest_event_id;
            cache.cursor = None;
            cache.fills = Arc::new(Vec::new());
        } else if cache.oldest != status.oldest_event_id {
            cache.oldest = status.oldest_event_id;
            match status.oldest_event_id {
                Some(oldest) => {
                    // A sliding max-events window advances oldest on nearly
                    // every request. Keep the cached tail and prune only the
                    // evicted prefix; a reset is needed only when our scan
                    // cursor itself fell behind the retained window.
                    if cache.cursor.is_none_or(|cursor| cursor < oldest) {
                        cache.cursor = None;
                        Arc::make_mut(&mut cache.fills).clear();
                    } else {
                        Arc::make_mut(&mut cache.fills).retain(|event| event.event_id >= oldest);
                    }
                }
                None => {
                    cache.cursor = None;
                    Arc::make_mut(&mut cache.fills).clear();
                }
            }
        }
        if cache.cursor != status.last_event_id {
            let mut after = cache.cursor;
            let mut collected = Vec::new();
            loop {
                let page = self.client.events(after, 1_000, 0).await?;
                for event in &page.events {
                    if matches!(event.kind, MatchEventKind::Fill | MatchEventKind::Amended) {
                        collected.push(*event);
                    }
                }
                let next = page.next_after;
                if !page.has_more {
                    cache.cursor = next.or(after);
                    break;
                }
                match next {
                    Some(next) if Some(next) != after => after = Some(next),
                    _ => {
                        cache.cursor = next.or(after);
                        break;
                    }
                }
            }
            if !collected.is_empty() {
                Arc::make_mut(&mut cache.fills).extend(collected);
            }
            // If the window was empty at status time, advance to the tail so
            // we do not rescan an empty page on every request.
            if cache.cursor.is_none() && status.last_event_id.is_none() {
                cache.cursor = None;
            }
        }
        Ok(cache.fills.clone())
    }

    /// Newest-first retained order history for one user. `before_seq` is an
    /// exclusive ledger `created_seq` cursor. Spot uses the reconciliation
    /// projection plus batched full views; perp reads the user-scoped retained
    /// order key (JSON-safe ids decoded into views by the client).
    pub(crate) async fn history_summaries(
        &self,
        user: u64,
        before_seq: u64,
        limit: usize,
    ) -> Result<Vec<ExchangeOrderSummary>, ApiError> {
        let limit = limit.clamp(1, 1_000);
        if let Some(perp) = &self.perp {
            let views = perp.orders_for_user(user, before_seq, limit).await?;
            return Ok(views
                .iter()
                .filter(|view| view.order.user == user)
                .map(Self::summary_from_perp_view)
                .collect());
        }
        if let Some(delivery) = &self.delivery {
            let views = delivery.orders_for_user(user, before_seq, limit).await?;
            return Ok(views
                .iter()
                .filter(|view| view.order.user == user)
                .map(Self::summary_from_perp_view)
                .collect());
        }
        let Some(ledger) = &self.ledger else {
            return Ok(Vec::new());
        };
        let mut views: Vec<OrderView> = ledger
            .orders_for_user(user)
            .await?
            .into_iter()
            .filter(|view| view.order.created_seq < before_seq)
            .collect();
        views.sort_by(|left, right| {
            right
                .order
                .created_seq
                .cmp(&left.order.created_seq)
                .then_with(|| right.order.id.cmp(&left.order.id))
        });
        views.truncate(limit);
        Ok(views.iter().map(Self::summary_from_ledger_view).collect())
    }

    fn remember_leverage(&self, sequence: Option<u64>, leverage: u32) {
        if self.product != Product::Perpetual && self.product != Product::Delivery {
            return;
        }
        if let Some(sequence) = sequence {
            self.leverages
                .lock()
                .expect("leverage metadata lock")
                .insert(sequence, leverage);
        }
    }

    fn take_leverage(&self, sequence: u64) -> Option<u32> {
        self.leverages
            .lock()
            .expect("leverage metadata lock")
            .remove(&sequence)
    }

    fn restore_leverage(&self, sequence: u64, leverage: u32) {
        self.leverages
            .lock()
            .expect("leverage metadata lock")
            .insert(sequence, leverage);
    }

    /// Clears only the short-lived serialized state/event bodies; callers
    /// that hold `&DemoApp` can use this synchronously after a local write.
    pub(crate) fn invalidate_json_caches(&self) {
        self.state_json_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.events_json_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    /// Called after every accepted engine or ledger write so the desk never
    /// shows a stale own order for longer than the engine's own
    /// read-after-write visibility.
    pub(crate) async fn invalidate_caches(&self) {
        // Symbol config is separate and immutable once trading starts; its
        // cache is cleared on ConfigureSymbol rather than every write.
        self.state_cache.lock().await.clear();
        self.invalidate_json_caches();
        *self.full_book_cache.lock().await = None;
        if let Some(perp) = &self.perp {
            perp.clear_user_state_cache().await;
        }
        if let Some(delivery) = &self.delivery {
            delivery.clear_user_state_cache().await;
        }
    }

    /// A resting or parked order plus its product/leverage tag and freeze
    /// estimate. Perp ledger targets are enriched asynchronously from the
    /// replicated order view (see [`Self::enrich_perp_economics`]); the
    /// in-memory `leverages` map remains the fallback for inline demo targets.
    fn desk_orders(&self, orders: &[Order], symbol: &SymbolConfig) -> Vec<DeskOrder> {
        let leverages = self.leverages.lock().expect("leverage metadata lock");
        orders
            .iter()
            .map(|order| {
                let leverage =
                    if self.product == Product::Perpetual || self.product == Product::Delivery {
                        leverages.get(&order.sequence).copied()
                    } else {
                        None
                    };
                let economics = match (self.product, leverage) {
                    (Product::Perpetual, None) | (Product::Options, _) => None,
                    (Product::Delivery, None) => None,
                    (Product::Delivery, Some(leverage)) => estimate_delivery_ledger_economics(
                        order,
                        symbol,
                        self.delivery_multiplier_fixed
                            .unwrap_or(Fixed::from_units(1)),
                        leverage,
                        false,
                    ),
                    _ => {
                        estimate_order_economics(order, symbol, self.product, leverage.unwrap_or(1))
                    }
                };
                DeskOrder {
                    order: *order,
                    product: self.product,
                    leverage,
                    economics,
                }
            })
            .collect()
    }

    /// Resolve resting/parked perp order economics from the perp ledger's
    /// authoritative order view. The ledger knows the leverage and reduce-only
    /// flag even after a BFF restart or an out-of-process dispatcher bind, so
    /// the state projection no longer leaves every perp Freeze cell blank.
    async fn enrich_perp_economics(&self, entries: &mut [DeskOrder], symbol: &SymbolConfig) {
        let Some(perp) = &self.perp else {
            return;
        };
        if self.product != Product::Perpetual || entries.is_empty() {
            return;
        }
        use futures::StreamExt;
        let sequences: Vec<u64> = entries.iter().map(|entry| entry.order.sequence).collect();
        let mut views: HashMap<u64, matchengine_perp_ledger::types::OrderView> = HashMap::new();
        let mut pending = sequences;
        // A newly bound order can be visible in the engine book a few ms before
        // its `BindPerpOrder` ledger mapping is visible to this read. Retry
        // missing sequences briefly in ledger-only mode so the first state
        // snapshot (and its cache entry) does not strand an order with a blank
        // Freeze cell. Non-ledger targets skip the retry.
        let attempts = if self.order_entry == OrderEntryMode::Ledger {
            4
        } else {
            1
        };
        for attempt in 0..attempts {
            if pending.is_empty() {
                break;
            }
            if attempt > 0 {
                tokio::time::sleep(crate::poll::retry_delay(attempt as usize - 1)).await;
            }
            let fetched: Vec<(u64, Option<matchengine_perp_ledger::types::OrderView>)> =
                futures::stream::iter(pending)
                    .map(|sequence| async move {
                        (
                            sequence,
                            perp.order_by_sequence(sequence).await.ok().flatten(),
                        )
                    })
                    .buffer_unordered(8)
                    .collect()
                    .await;
            let mut missing = Vec::new();
            for (sequence, view) in fetched {
                match view {
                    Some(view) => {
                        views.insert(sequence, view);
                    }
                    None => missing.push(sequence),
                }
            }
            pending = missing;
        }
        for entry in entries {
            let Some(view) = views.get(&entry.order.sequence) else {
                continue;
            };
            let leverage = view.order.leverage;
            if leverage == 0 {
                continue;
            }
            entry.leverage = Some(leverage);
            if let Some(economics) = estimate_perp_ledger_economics(
                &entry.order,
                symbol,
                leverage,
                view.order.reduce_only,
            ) {
                entry.economics = Some(economics);
            }
        }
    }

    /// Resolve resting/parked delivery order economics from the delivery
    /// ledger's authoritative view and replicated contract multiplier.
    async fn enrich_delivery_economics(&self, entries: &mut [DeskOrder], symbol: &SymbolConfig) {
        let Some(delivery) = &self.delivery else {
            return;
        };
        if self.product != Product::Delivery || entries.is_empty() {
            return;
        }
        let spec = delivery.contract().await.ok().flatten();
        let multiplier = spec
            .as_ref()
            .map(|spec| spec.contract_multiplier)
            .or(self.delivery_multiplier_fixed)
            .unwrap_or(Fixed::from_units(1));
        let fee_rate = spec.as_ref().map(|spec| {
            spec.maker_fee_rate
                .max(spec.taker_fee_rate)
                .max(Fixed::ZERO)
        });
        use futures::StreamExt;
        let sequences: Vec<u64> = entries.iter().map(|entry| entry.order.sequence).collect();
        let mut views: HashMap<u64, matchengine_perp_ledger::types::OrderView> = HashMap::new();
        let mut pending = sequences;
        let attempts = if self.order_entry == OrderEntryMode::Ledger {
            4
        } else {
            1
        };
        for attempt in 0..attempts {
            if pending.is_empty() {
                break;
            }
            if attempt > 0 {
                tokio::time::sleep(crate::poll::retry_delay(attempt as usize - 1)).await;
            }
            let fetched: Vec<(u64, Option<matchengine_perp_ledger::types::OrderView>)> =
                futures::stream::iter(pending)
                    .map(|sequence| async move {
                        (
                            sequence,
                            delivery.order_by_sequence(sequence).await.ok().flatten(),
                        )
                    })
                    .buffer_unordered(8)
                    .collect()
                    .await;
            let mut missing = Vec::new();
            for (sequence, view) in fetched {
                match view {
                    Some(view) => {
                        views.insert(sequence, view);
                    }
                    None => missing.push(sequence),
                }
            }
            pending = missing;
        }
        for entry in entries {
            let Some(view) = views.get(&entry.order.sequence) else {
                continue;
            };
            let leverage = view.order.leverage;
            if leverage == 0 {
                continue;
            }
            entry.leverage = Some(leverage);
            let economics = match fee_rate {
                Some(fee_rate) => estimate_delivery_contract_ledger_economics(
                    &entry.order,
                    symbol,
                    multiplier,
                    leverage,
                    view.order.reduce_only,
                    fee_rate,
                ),
                None => estimate_delivery_ledger_economics(
                    &entry.order,
                    symbol,
                    multiplier,
                    leverage,
                    view.order.reduce_only,
                ),
            };
            if let Some(economics) = economics {
                entry.economics = Some(economics);
            }
        }
    }

    /// Coalesces concurrent cursor checks while keeping each finished call
    /// uncached: a caller arriving after completion issues a fresh status RPC.
    async fn shared_events_status(&self) -> Result<EventsStatus, ApiError> {
        let flight = &self.status_flight;
        let client = &self.client;
        flight.run(|| client.events_status()).await
    }

    /// Monotonic engine event cursor for one user-scoped snapshot response.
    /// The cursor is captured before reading user orders/account data so a
    /// concurrent private event makes the snapshot conservatively stale
    /// instead of silently dropping an update.
    pub(crate) async fn events_version(&self) -> Option<EventId> {
        self.shared_events_status()
            .await
            .ok()
            .and_then(|status| status.last_event_id)
    }

    /// Returns a cached bounded snapshot for one user (or the legacy all-user
    /// view), gated by the engine event cursor. A cached snapshot is reused
    /// only while the cursor and TTL still match; an out-of-process dispatcher
    /// bind/cancel/amend advances the cursor and forces a fresh state read.
    /// `fresh` bypasses and repopulates both the state and full-book caches.
    /// Returns `(state, freshly_fetched)` so the caller can also refresh
    /// per-user ledger views.
    async fn state(
        &self,
        depth: usize,
        user_id: Option<u64>,
        fresh: bool,
    ) -> Result<(EngineState, bool), ApiError> {
        let depth = depth.clamp(1, 200);
        let key = (depth, user_id);
        let mut prefetched = None;
        if !fresh {
            // Validate a cached snapshot without holding the cache lock across
            // the status RPC: concurrent readers share one coalesced status
            // check and no longer queue behind a single global mutex.
            let cached = {
                let cache = self.state_cache.lock().await;
                cache
                    .get(&key)
                    .filter(|cached| cached.fetched_at.elapsed() < STATE_CACHE_TTL)
                    .cloned()
            };
            if let Some(cached) = cached {
                match self.shared_events_status().await {
                    Ok(status) if status.last_event_id == cached.version => {
                        return Ok((cached.state, false));
                    }
                    Ok(status) => prefetched = Some(status),
                    Err(_) => {
                        // Keep serving the last good snapshot while the engine
                        // status RPC is unavailable; the TTL still expires.
                        return Ok((cached.state, false));
                    }
                }
            }
        }
        // Held across the fetch so concurrent pollers for the same view queue
        // behind one refresh; a peer may have refreshed while we waited.
        let mut cache = self.state_cache.lock().await;
        if !fresh
            && let Some(cached) = cache.get(&key).cloned()
            && cached.fetched_at.elapsed() < STATE_CACHE_TTL
        {
            let status = match prefetched.take() {
                Some(status) => Some(status),
                None => match self.shared_events_status().await {
                    Ok(status) => Some(status),
                    Err(_) => return Ok((cached.state, false)),
                },
            };
            if let Some(status) = status {
                if status.last_event_id == cached.version {
                    return Ok((cached.state, false));
                }
                prefetched = Some(status);
            }
        }
        let state = self.fetch_state(depth, user_id, prefetched, fresh).await?;
        cache.insert(
            key,
            CachedState {
                fetched_at: Instant::now(),
                version: state.events.last_event_id,
                state: state.clone(),
            },
        );
        if cache.len() > MAX_STATE_CACHE_ENTRIES {
            let oldest = cache
                .iter()
                .min_by_key(|(_, cached)| cached.fetched_at)
                .map(|(key, _)| *key);
            if let Some(key) = oldest {
                cache.remove(&key);
            }
        }
        Ok((state, true))
    }

    /// Serialized compact `/api/v1/state` snapshot (`include_backends=false`).
    /// A short per-query cache serves sub-10 ms poll bursts from cached JSON
    /// bytes; local writes clear it and the cached build is still validated by
    /// the engine event cursor through [`Self::state`].
    async fn state_json_compact(
        &self,
        depth: usize,
        user_id: Option<u64>,
        fresh: bool,
    ) -> Result<Bytes, ApiError> {
        let depth = depth.clamp(1, 200);
        let key = (depth, user_id);
        let slot = {
            let mut map = self
                .state_json_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if map.len() >= MAX_STATE_JSON_CACHE_ENTRIES && !map.contains_key(&key) {
                map.clear();
            }
            map.entry(key)
                .or_insert_with(|| Arc::new(AsyncMutex::new(None)))
                .clone()
        };
        let mut guard = slot.lock().await;
        if !fresh
            && let Some(cached) = guard.as_ref()
            && cached.fetched_at.elapsed() < STATE_JSON_CACHE_TTL
        {
            return Ok(cached.bytes.clone());
        }
        let (state_result, perp_result, backend_info) = tokio::join!(
            self.state(depth, user_id, fresh),
            self.perp_view(user_id.unwrap_or(0)),
            self.info_resolved(),
        );
        let (state, _) = state_result?;
        let perp = perp_result?;
        let response = build_state_response(
            self.public_id(),
            self.target_id().to_string(),
            self.product,
            backend_info,
            None,
            state,
            perp,
        );
        let bytes = Bytes::from(
            serde_json::to_vec(&response)
                .map_err(|error| ApiError::decode(format!("state json: {error}")))?,
        );
        *guard = Some(CachedStateJson {
            fetched_at: Instant::now(),
            bytes: bytes.clone(),
        });
        Ok(bytes)
    }

    /// Ledger-backed balances for the terminal wallet. A target without a
    /// ledger returns `ledger: false`; the desk never presents its demo freeze
    /// estimate as a real balance. Non-enforced targets skip the engine read.
    async fn assets(&self, user_id: u64) -> Result<AssetsState, ApiError> {
        if let Some(perp) = &self.perp {
            let symbol: SymbolConfig = self.symbol_config_cached().await?;
            let asset = matchengine_ledger::types::asset_id(&symbol.quote_asset.code);
            let view = perp.account(user_id, asset).await?;
            return Ok(AssetsState {
                schema_version: SCHEMA_VERSION,
                target: self.public_id(),
                user_id,
                enforced: true,
                ledger: true,
                source_target: self.public_id(),
                balances: vec![AssetBalance {
                    asset: symbol.quote_asset.code.clone(),
                    free: view.available,
                    locked: view.held,
                }],
                spot_balances: None,
            });
        }
        if let Some(delivery) = &self.delivery {
            let symbol: SymbolConfig = self.symbol_config_cached().await?;
            let asset = matchengine_delivery_ledger::types::asset_id(&symbol.base_asset.code);
            let view = delivery.account(user_id, asset).await?;
            return Ok(AssetsState {
                schema_version: SCHEMA_VERSION,
                target: self.public_id(),
                user_id,
                enforced: true,
                ledger: true,
                source_target: self.public_id(),
                balances: vec![AssetBalance {
                    asset: symbol.base_asset.code.clone(),
                    free: view.available,
                    locked: view.held,
                }],
                spot_balances: None,
            });
        }
        // Options collateral lives in the options ledger, not the spot ledger.
        // The wallet reads it through the same `/demo/api/assets` surface so
        // spot, perp and options accounts share one balance shape.
        if let Some(options) = &self.options {
            let symbol: SymbolConfig = self.symbol_config_cached().await?;
            let view = options.user_state(user_id).await?;
            return Ok(AssetsState {
                schema_version: SCHEMA_VERSION,
                target: self.public_id(),
                user_id,
                enforced: true,
                ledger: true,
                source_target: self.public_id(),
                balances: vec![AssetBalance {
                    asset: symbol.quote_asset.code.clone(),
                    free: view.account.available,
                    locked: view.account.held,
                }],
                spot_balances: None,
            });
        }
        let Some(ledger) = &self.ledger else {
            return Ok(AssetsState {
                schema_version: SCHEMA_VERSION,
                target: self.public_id(),
                user_id,
                enforced: false,
                ledger: false,
                source_target: self.public_id(),
                balances: Vec::new(),
                spot_balances: None,
            });
        };
        let symbol: SymbolConfig = self.symbol_config_cached().await?;
        let balances = ledger.assets(user_id, &symbol).await?;
        Ok(AssetsState {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            user_id,
            enforced: true,
            ledger: true,
            source_target: self.public_id(),
            balances,
            spot_balances: None,
        })
    }

    /// One ledger lookup for a private-stream order context. No waits or book
    /// fallback: callers decide whether to retry and which sequence identities
    /// to try.
    async fn stream_order_ledger_once(&self, sequence: u64) -> Option<StreamOrder> {
        if let Some(perp) = &self.perp {
            let view = perp.order_for_sequence(sequence).await.ok().flatten()?;
            let intent_id = Some(view.order.id);
            let order = view.order;
            return Some(StreamOrder {
                user: order.user,
                client_key: order.client_key,
                intent_id,
                client_order_id: view.client_order_id.clone(),
                engine_order: order.engine_order,
                price: order.price,
                volume: order.volume,
                filled_volume: order.filled_volume,
                remaining: order.open_volume(),
                reduce_only: order.reduce_only,
            });
        }
        if let Some(delivery) = &self.delivery {
            let view = delivery.order_for_sequence(sequence).await.ok().flatten()?;
            let intent_id = Some(view.order.id);
            let order = view.order;
            return Some(StreamOrder {
                user: order.user,
                client_key: order.client_key,
                intent_id,
                client_order_id: view.client_order_id.clone(),
                engine_order: order.engine_order,
                price: order.price,
                volume: order.volume,
                filled_volume: order.filled_volume,
                remaining: order.open_volume(),
                reduce_only: order.reduce_only,
            });
        }
        let ledger = self.ledger.as_ref()?;
        let view = ledger.view_by_sequence(sequence).await.ok().flatten()?;
        let intent_id = Some(view.order.id);
        let order = view.order;
        Some(StreamOrder {
            user: order.user,
            client_key: order.client_key,
            intent_id,
            client_order_id: view.client_order_id,
            engine_order: order.engine_order,
            price: order.price,
            volume: order.volume,
            filled_volume: order.filled_volume,
            remaining: order.open_volume(),
            reduce_only: false,
        })
    }

    /// Resolve a private-stream event from the engine book when its ledger
    /// bind/confirm is not visible. A ledger-backed target bypasses the 1 s
    /// shared book cache here: the bind race happens just after an engine
    /// write, and the cached snapshot can predate the order. The fallback has
    /// no ledger client id, so `client_key = 0` tells the frame normalizer not
    /// to fabricate `"0"` as `clientOrderId`.
    async fn stream_order_book_fallback(
        &self,
        sequence: u64,
        previous: Option<u64>,
    ) -> Option<StreamOrder> {
        let ledger_backed = self.ledger.is_some() || self.perp.is_some() || self.delivery.is_some();
        let (orders, stops) = if ledger_backed {
            self.full_book_at(true, None).await.ok()?
        } else {
            self.full_book().await.ok()?
        };
        let find = |wanted: u64| {
            orders
                .iter()
                .chain(stops.iter())
                .find(|order| order.sequence == wanted)
        };
        let order = find(sequence).or_else(|| previous.and_then(find))?;
        let user = order.owner_id?;
        Some(StreamOrder {
            user,
            // A fresh engine-book read has no ledger identity. Zero keeps the
            // frame normalizer from inventing a client id; callers still get
            // the owner, price and remaining volume.
            client_key: 0,
            intent_id: None,
            client_order_id: None,
            engine_order: *order,
            price: order.price,
            volume: order.volume,
            filled_volume: Fixed::ZERO,
            remaining: order.open_volume(),
            reduce_only: false,
        })
    }

    /// Resolve one engine sequence against the live ledger with a bounded
    /// bind/confirm wait. An amended event may carry its new sequence before
    /// the ledger moves the mapping, or after it removed the previous one; try
    /// both identities on each attempt so neither ordering waits out the whole
    /// budget. Then fall back to a fresh engine-book owner read.
    async fn stream_order_wait(&self, sequence: u64, previous: Option<u64>) -> Option<StreamOrder> {
        let ledger_backed = self.ledger.is_some() || self.perp.is_some() || self.delivery.is_some();
        if ledger_backed {
            for attempt in 0..STREAM_ORDER_BIND_ATTEMPTS {
                if let Some(order) = self.stream_order_ledger_once(sequence).await {
                    return Some(order);
                }
                if let Some(previous) = previous
                    && previous != sequence
                    && let Some(order) = self.stream_order_ledger_once(previous).await
                {
                    return Some(order);
                }
                if attempt + 1 < STREAM_ORDER_BIND_ATTEMPTS {
                    tokio::time::sleep(crate::poll::retry_delay(attempt)).await;
                }
            }
        }
        self.stream_order_book_fallback(sequence, previous).await
    }

    /// Resolve one engine sequence to the owning user and current order terms
    /// for the desk private stream. Ledger-backed targets use the replicated
    /// intent; the legacy inline path falls back to the cached engine book.
    pub(crate) async fn stream_order(&self, sequence: u64) -> Option<StreamOrder> {
        self.stream_order_wait(sequence, None).await
    }

    /// Resolve an amended event across both its post-amend and previous
    /// sequence identities while their ledger binding settles.
    pub(crate) async fn stream_order_amended(
        &self,
        sequence: u64,
        previous: Option<u64>,
    ) -> Option<StreamOrder> {
        self.stream_order_wait(sequence, previous).await
    }

    pub(crate) async fn stream_asset_codes(&self) -> Option<(String, String)> {
        let symbol: SymbolConfig = self.symbol_config_cached().await.ok()?;
        Some((symbol.base_asset.code, symbol.quote_asset.code))
    }

    /// Fresh futures `ACCOUNT_UPDATE` body for one perp user after a match
    /// event. Uses the uncached perp read so a fill is reflected immediately.
    pub(crate) async fn stream_perp_account_update(
        &self,
        user_id: u64,
        event_id: Option<EventId>,
    ) -> Option<Value> {
        let symbol: SymbolConfig = self.symbol_config_cached().await.ok()?;
        let (asset_code, view) = if let Some(perp) = self.perp.as_ref() {
            let asset = matchengine_ledger::types::asset_id(&symbol.quote_asset.code);
            let view = perp.user_state_now(user_id, asset).await.ok()?;
            (symbol.quote_asset.code.clone(), view)
        } else {
            let delivery = self.delivery.as_ref()?;
            let asset = matchengine_delivery_ledger::types::asset_id(&symbol.base_asset.code);
            let view = delivery.user_state_now(user_id, asset).await.ok()?;
            (symbol.base_asset.code.clone(), view)
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |value| value.as_millis() as u64);
        let total = view.account.available + view.account.held;
        let balances = json!([{
            "a": asset_code,
            "wb": total,
            "cw": view.account.available,
            "bc": 0,
        }]);
        let positions: Vec<Value> = view
            .positions
            .iter()
            .filter(|row| row.position.size != Fixed::ZERO)
            .map(|row| {
                let position = row.position;
                let unrealized = view.mark.map_or(Fixed::ZERO, |mark| {
                    (mark.mark - position.entry_price) * position.size
                });
                json!({
                    "s": self.public_id(),
                    "pa": position.size,
                    "ep": position.entry_price,
                    "up": unrealized,
                    "mt": "isolated",
                    "iw": position.margin,
                    "ps": if position.size >= Fixed::ZERO { "LONG" } else { "SHORT" },
                    "i": position.instrument,
                    "pnl": position.realized_pnl,
                    "liq": position.liquidation_price,
                    "fi": position.funding_index,
                })
            })
            .collect();
        let mut frame = json!({
            "e": "ACCOUNT_UPDATE",
            "E": now,
            "T": now,
            "u": user_id,
            "a": {
                "m": "ORDER",
                "B": balances,
                "P": positions,
            },
            "acct": {
                "available": view.account.available,
                "held": view.account.held,
            },
            // Additive live risk/mark fields so the terminal patches the perp
            // ticket/risk panels from the private socket without a state poll.
            "mark": view.mark,
            "instrument_risk": view.instrument_risk,
            "account_risk": view.account_risk,
        });
        if let Some(event_id) = event_id {
            frame["eventId"] = json!(format!("{}:{}", event_id.log_index, event_id.ordinal));
            frame["logIndex"] = json!(event_id.log_index);
            frame["ordinal"] = json!(event_id.ordinal);
        }
        Some(frame)
    }

    /// Per-user perp collateral/positions/mark for the state response. Spot
    /// targets return `None`; a perpetual target with no perp ledger configured
    /// also returns `None`.
    pub(crate) async fn perp_view(&self, user_id: u64) -> Result<Option<PerpStateView>, ApiError> {
        if self.perp.is_none() && self.delivery.is_none() {
            return Ok(None);
        }
        let symbol: SymbolConfig = self.symbol_config_cached().await?;
        let (instrument, view) = if let Some(perp) = &self.perp {
            let asset = matchengine_ledger::types::asset_id(&symbol.quote_asset.code);
            // /state is the authoritative desk snapshot: bypass the 1 s poll
            // cache so an out-of-process ledger mutation (conditional cancel,
            // fill, bind) is reflected as soon as the engine event cursor
            // advances.
            let view = perp.user_state_now(user_id, asset).await?;
            (perp.instrument_id(), view)
        } else if let Some(delivery) = &self.delivery {
            let asset = matchengine_delivery_ledger::types::asset_id(&symbol.base_asset.code);
            let view = delivery.user_state_now(user_id, asset).await?;
            (delivery.instrument_id(), view)
        } else {
            return Ok(None);
        };
        Ok(Some(PerpStateView {
            instrument,
            account: view.account,
            positions: view.positions,
            mark: view.mark,
            risk: view.instrument_risk,
            account_risk: view.account_risk,
            conditionals: view.conditionals,
            transfers: view.transfers,
            seq: view.seq,
        }))
    }

    /// Quote asset code from the applied symbol configuration (for example
    /// `USDT` on a perp target and `USD` on an options target).
    async fn quote_code(&self) -> Result<String, ApiError> {
        let symbol: SymbolConfig = self.symbol_config_cached().await?;
        Ok(symbol.quote_asset.code)
    }

    /// Reads ledger balances for an arbitrary symbol through this backend's
    /// ledger client. The ledger is account-wide, so a non-enforced target can
    /// still show its base/quote balances when another target owns the client.
    async fn ledger_balances(
        &self,
        user_id: u64,
        symbol: &SymbolConfig,
    ) -> Result<Vec<AssetBalance>, ApiError> {
        match &self.ledger {
            Some(ledger) => ledger.assets(user_id, symbol).await,
            None => Ok(Vec::new()),
        }
    }

    /// Balances for extra asset codes on one enforced ledger (wallet
    /// aggregation across spot/perp/options targets).
    async fn ledger_asset_balances(
        &self,
        user_id: u64,
        codes: &[String],
    ) -> Result<Vec<crate::ledger_flow::AssetBalance>, ApiError> {
        match &self.ledger {
            Some(ledger) => ledger.asset_balances(user_id, codes).await,
            None => Ok(Vec::new()),
        }
    }

    /// Return the shared full-book snapshot, refreshing it at most once per
    /// TTL. The async lock coalesces concurrent callers behind one engine read.
    async fn full_book(&self) -> Result<(Arc<Vec<Order>>, Arc<Vec<Order>>), ApiError> {
        self.full_book_at(false, None).await
    }

    /// `version` is the engine event cursor the caller expects; when it differs
    /// from the cached snapshot's cursor the book is re-read even within the
    /// TTL so an out-of-process bind/cancel/amend cannot leak through.
    async fn full_book_at(
        &self,
        fresh: bool,
        version: Option<EventId>,
    ) -> Result<(Arc<Vec<Order>>, Arc<Vec<Order>>), ApiError> {
        let mut cache = self.full_book_cache.lock().await;
        if let Some(snapshot) = cache.as_ref()
            && !fresh
            && snapshot.fetched_at.elapsed() < FULL_BOOK_CACHE_TTL
            && version.is_none_or(|expected| snapshot.version == Some(expected))
        {
            return Ok((snapshot.orders.clone(), snapshot.stops.clone()));
        }
        let orders: Arc<Vec<Order>> = Arc::new(self.read_json("orderbook_orders").await?);
        let stops: Arc<Vec<Order>> = Arc::new(self.read_json("orderbook_stops").await?);
        *cache = Some(FullBookCache {
            fetched_at: Instant::now(),
            version,
            orders: orders.clone(),
            stops: stops.clone(),
        });
        Ok((orders, stops))
    }

    /// Build one bounded, newest-first page from the shared full-book cache.
    /// Owner filtering happens in the BFF, never as an engine query.
    /// Complete newest-first owner order list across every engine page,
    /// including parked stops. The cursor walks `sequence < before`, so a
    /// caller can page through >200 open orders and cancel all of them without
    /// a truncated display window.
    async fn owner_orders_in_book(
        &self,
        prefix: &str,
        user_id: u64,
    ) -> Result<Vec<Order>, ApiError> {
        let mut rows = Vec::new();
        let mut before = u64::MAX;
        loop {
            let page: OrderPage = self
                .read_json(&format!("{prefix}:{user_id}:{before}:200"))
                .await?;
            let has_more = page.has_more;
            let next_before = page.next_before;
            rows.extend(page.orders);
            if !has_more {
                break;
            }
            match next_before {
                Some(next) if next < before => before = next,
                _ => break,
            }
        }
        Ok(rows)
    }

    /// The owner's complete resting orders and parked stops, kept separate so
    /// the user-scoped desk APIs do not need to read or expose the full book.
    pub(crate) async fn open_orders_for_owner_partitioned(
        &self,
        user_id: u64,
    ) -> Result<(Vec<Order>, Vec<Order>), ApiError> {
        let orders = self
            .owner_orders_in_book("orderbook_orders_by_owner", user_id)
            .await?;
        let stops = self
            .owner_orders_in_book("orderbook_stops_by_owner", user_id)
            .await?;
        Ok((orders, stops))
    }

    pub(crate) async fn open_orders_for_owner(&self, user_id: u64) -> Result<Vec<Order>, ApiError> {
        let (orders, stops) = self.open_orders_for_owner_partitioned(user_id).await?;
        let mut seen = std::collections::HashSet::new();
        let mut rows = Vec::with_capacity(orders.len() + stops.len());
        for order in orders.into_iter().chain(stops) {
            if seen.insert(order.sequence) {
                rows.push(order);
            }
        }
        rows.sort_by_key(|order| order.sequence);
        Ok(rows)
    }

    /// User-scoped open orders with freeze/leverage metadata for the terminal
    /// snapshot, openOrders routes and write reconciliation. Reads only the
    /// caller's owner-indexed pages and their ledger order views; never the
    /// full engine book, node status, target catalog or event retention.
    pub(crate) async fn user_open_orders(
        &self,
        user_id: u64,
    ) -> Result<Vec<DeskUserOrder>, ApiError> {
        use futures::StreamExt;
        let symbol = self.symbol_config_cached().await?;
        let (orders, stops) = self.open_orders_for_owner_partitioned(user_id).await?;
        let sequences: Vec<u64> = orders
            .iter()
            .chain(stops.iter())
            .map(|order| order.sequence)
            .collect();
        let mut summaries: HashMap<u64, ExchangeOrderSummary> = HashMap::new();
        if self.perp.is_some() || self.delivery.is_some() || self.ledger.is_some() {
            let attempts = if self.order_entry == OrderEntryMode::Ledger {
                4
            } else {
                1
            };
            let mut pending = sequences;
            for attempt in 0..attempts {
                if pending.is_empty() {
                    break;
                }
                if attempt > 0 {
                    tokio::time::sleep(crate::poll::retry_delay(attempt - 1)).await;
                }
                let fetched: Vec<(u64, Option<ExchangeOrderSummary>)> =
                    futures::stream::iter(pending)
                        .map(|sequence| async move {
                            let summary = self
                                .exchange_summary_by_sequence(sequence)
                                .await
                                .ok()
                                .flatten();
                            (sequence, summary)
                        })
                        .buffer_unordered(8)
                        .collect()
                        .await;
                let mut missing = Vec::new();
                for (sequence, summary) in fetched {
                    match summary {
                        Some(summary) => {
                            summaries.insert(sequence, summary);
                        }
                        None => missing.push(sequence),
                    }
                }
                pending = missing;
            }
        }
        let delivery_economics = if self.product == Product::Delivery {
            let spec = match &self.delivery {
                Some(delivery) => delivery.contract().await.ok().flatten(),
                None => None,
            };
            let multiplier = spec
                .as_ref()
                .map(|spec| spec.contract_multiplier)
                .or(self.delivery_multiplier_fixed)
                .unwrap_or(Fixed::from_units(1));
            let fee_rate = spec.as_ref().map(|spec| {
                spec.maker_fee_rate
                    .max(spec.taker_fee_rate)
                    .max(Fixed::ZERO)
            });
            Some((multiplier, fee_rate))
        } else {
            None
        };
        let ledger_backed = self.ledger.is_some() || self.perp.is_some() || self.delivery.is_some();
        let mut result = Vec::with_capacity(orders.len() + stops.len());
        for (mut list, parked) in [(orders, false), (stops, true)] {
            list.sort_by_key(|order| std::cmp::Reverse(order.sequence));
            for order in list {
                let summary = summaries.get(&order.sequence).cloned();
                // In ledger-backed modes the engine owner index can briefly
                // contain an order whose ledger intent is already terminal or
                // was pruned, or a legacy unbound engine order. Never expose
                // either as a normal NEW row; an unbound resting order can be
                // cancelled directly by engine sequence through the public
                // cancel path.
                if ledger_backed && summary.is_none() {
                    continue;
                }
                if summary
                    .as_ref()
                    .is_some_and(|summary| terminal_exchange_status(&summary.status))
                {
                    continue;
                }
                let leverage = if matches!(self.product, Product::Perpetual | Product::Delivery) {
                    summary
                        .as_ref()
                        .and_then(|summary| summary.leverage)
                        .or_else(|| {
                            self.leverages
                                .lock()
                                .ok()
                                .and_then(|map| map.get(&order.sequence).copied())
                        })
                } else {
                    None
                };
                let reduce_only = summary.as_ref().is_some_and(|summary| summary.reduce_only);
                let economics = match self.product {
                    Product::Spot => estimate_order_economics(&order, &symbol, Product::Spot, 1),
                    Product::Perpetual => match leverage {
                        Some(leverage) if leverage != 0 => {
                            if summary
                                .as_ref()
                                .is_some_and(|summary| summary.leverage.is_some())
                            {
                                estimate_perp_ledger_economics(
                                    &order,
                                    &symbol,
                                    leverage,
                                    reduce_only,
                                )
                            } else {
                                estimate_order_economics(
                                    &order,
                                    &symbol,
                                    Product::Perpetual,
                                    leverage,
                                )
                            }
                        }
                        _ => None,
                    },
                    Product::Delivery => {
                        let (multiplier, fee_rate) =
                            delivery_economics.unwrap_or((Fixed::from_units(1), None));
                        match leverage {
                            Some(leverage) if leverage != 0 => match fee_rate {
                                Some(fee_rate) => estimate_delivery_contract_ledger_economics(
                                    &order,
                                    &symbol,
                                    multiplier,
                                    leverage,
                                    reduce_only,
                                    fee_rate,
                                ),
                                None => estimate_delivery_ledger_economics(
                                    &order,
                                    &symbol,
                                    multiplier,
                                    leverage,
                                    reduce_only,
                                ),
                            },
                            _ => None,
                        }
                    }
                    Product::Options => None,
                };
                result.push(DeskUserOrder {
                    engine_order: order,
                    projection: DeskOrderProjection {
                        order: DeskOrderTerms::from_order(&order),
                        economics,
                        leverage,
                        parked,
                    },
                    summary,
                });
            }
        }
        Ok(result)
    }

    async fn fetch_state(
        &self,
        depth: usize,
        user_id: Option<u64>,
        events: Option<EventsStatus>,
        fresh_book: bool,
    ) -> Result<EngineState, ApiError> {
        let symbol: SymbolConfig = self.symbol_config_cached().await?;
        let events = match events {
            Some(events) => events,
            None => self.shared_events_status().await?,
        };
        let depth_key = format!("orderbook_depth:{depth}");
        let (
            book_result,
            depth_result,
            sequence_result,
            spread_result,
            last_result,
            status_result,
            market_data,
        ) = tokio::join!(
            self.full_book_at(fresh_book, events.last_event_id),
            self.read_json::<BookDepth>(&depth_key),
            async {
                let sequence = self.read_text("orderbook_sequence").await?;
                sequence
                    .parse::<u64>()
                    .map_err(|error| ApiError::decode(format!("orderbook_sequence: {error}")))
            },
            self.read_optional_fixed("orderbook_spread"),
            self.read_optional_fixed("orderbook_last_trade_price"),
            self.client.node_status(),
            async {
                self.read_json::<Value>("marketdata_status")
                    .await
                    .ok()
                    .filter(|value| value.as_object().is_some_and(|object| !object.is_empty()))
            },
        );
        let (orders, stops) = book_result?;
        let order_page = page_from_book(
            orders.as_slice(),
            stops.as_slice(),
            StateBook::Orders,
            user_id,
        );
        let stop_page = page_from_book(
            orders.as_slice(),
            stops.as_slice(),
            StateBook::Stops,
            user_id,
        );
        let depth_state = depth_result?;
        let sequence = sequence_result?;
        let spread = spread_result?;
        let last_trade_price = last_result?;
        let status = status_result?;

        let leader_id = status.leader_id;
        let leader_addr = (!status.leader_addr.is_empty()).then_some(status.leader_addr);

        let mut all_orders = self.desk_orders(order_page.orders.as_slice(), &symbol);
        let mut all_stops = self.desk_orders(stop_page.orders.as_slice(), &symbol);
        self.enrich_perp_economics(&mut all_orders, &symbol).await;
        self.enrich_perp_economics(&mut all_stops, &symbol).await;
        self.enrich_delivery_economics(&mut all_orders, &symbol)
            .await;
        self.enrich_delivery_economics(&mut all_stops, &symbol)
            .await;
        // The bounded display page is also the freeze-estimate unit. Ledger
        // balances remain the authority when enforcement is enabled.
        let freeze = freeze_state(&all_orders, &all_stops);
        let orders_total = usize::try_from(order_page.total).unwrap_or(usize::MAX);
        let stops_total = usize::try_from(stop_page.total).unwrap_or(usize::MAX);

        Ok(EngineState {
            node: NodeState {
                id: self.engine_id,
                http_addr: self.http_addr.clone(),
                is_leader: leader_id == Some(self.engine_id),
                leader_id,
                leader_addr,
                term: status.term,
                raft_state: status.raft_state,
                healthy: status.healthy,
                ready: status.ready,
            },
            symbol: SymbolState {
                config: symbol,
                // There is no public `symbol_locked` read key; the first accepted
                // order is the point after which configuration is refused.
                locked: sequence > 0,
            },
            book: BookState {
                sequence,
                spread,
                last_trade_price,
                depth: DepthState {
                    bids: depth_state.bids,
                    asks: depth_state.asks,
                },
            },
            orders: OrdersState {
                total: orders_total,
                truncated: order_page.has_more,
                items: all_orders,
            },
            stops: OrdersState {
                total: stops_total,
                truncated: stop_page.has_more,
                items: all_stops,
            },
            freeze,
            events: EventsState {
                oldest_event_id: events.oldest_event_id,
                last_event_id: events.last_event_id,
                retained_events: events.retained_events,
                evictions_total: events.evictions_total,
                retention_limit: events.retention_limit,
            },
            market_data: MarketDataState {
                enabled: market_data.is_some(),
                status: market_data,
            },
        })
    }

    pub async fn book(&self, limit: usize) -> Result<FullBookResponse, ApiError> {
        let limit = limit.clamp(1, MAX_STATE_ORDERS);
        let sequence: u64 = self
            .read_text("orderbook_sequence")
            .await?
            .parse()
            .map_err(|error| ApiError::decode(format!("orderbook_sequence: {error}")))?;
        let symbol: SymbolConfig = self.symbol_config_cached().await?;
        let (orders, stops) = self.full_book().await?;
        let mut bids_page: Vec<Order> = orders
            .iter()
            .copied()
            .filter(|order| matches!(order.side, OrderSide::Buy))
            .collect();
        bids_page.sort_by(|a, b| b.price.cmp(&a.price).then(a.sequence.cmp(&b.sequence)));
        bids_page.truncate(limit);
        let mut asks_page: Vec<Order> = orders
            .iter()
            .copied()
            .filter(|order| matches!(order.side, OrderSide::Sell))
            .collect();
        asks_page.sort_by(|a, b| a.price.cmp(&b.price).then(a.sequence.cmp(&b.sequence)));
        asks_page.truncate(limit);
        let mut stops_page: Vec<Order> = stops.iter().copied().collect();
        stops_page.sort_by_key(|a| std::cmp::Reverse(a.sequence));
        stops_page.truncate(limit);
        let counts = OrderCounts {
            bids: orders
                .iter()
                .filter(|order| matches!(order.side, OrderSide::Buy))
                .count() as u64,
            asks: orders
                .iter()
                .filter(|order| matches!(order.side, OrderSide::Sell))
                .count() as u64,
            stops: stops.len() as u64,
        };
        let depth_state: BookDepth = self.read_json("orderbook_depth:200").await?;

        let mut all_orders = self.desk_orders(bids_page.as_slice(), &symbol);
        let mut all_asks = self.desk_orders(asks_page.as_slice(), &symbol);
        let mut all_stops = self.desk_orders(stops_page.as_slice(), &symbol);
        self.enrich_perp_economics(&mut all_orders, &symbol).await;
        self.enrich_perp_economics(&mut all_asks, &symbol).await;
        self.enrich_perp_economics(&mut all_stops, &symbol).await;
        self.enrich_delivery_economics(&mut all_orders, &symbol)
            .await;
        self.enrich_delivery_economics(&mut all_asks, &symbol).await;
        self.enrich_delivery_economics(&mut all_stops, &symbol)
            .await;
        let freeze = freeze_state(
            &{
                let mut combined = all_orders.clone();
                combined.extend(all_asks.iter().cloned());
                combined
            },
            &all_stops,
        );

        let mut bids = all_orders;
        let mut asks = all_asks;
        bids.sort_by(|a, b| {
            b.order
                .price
                .cmp(&a.order.price)
                .then(a.order.sequence.cmp(&b.order.sequence))
        });
        asks.sort_by(|a, b| {
            a.order
                .price
                .cmp(&b.order.price)
                .then(a.order.sequence.cmp(&b.order.sequence))
        });
        let bids_total = usize::try_from(counts.bids).unwrap_or(usize::MAX);
        let asks_total = usize::try_from(counts.asks).unwrap_or(usize::MAX);
        let stops_total = usize::try_from(counts.stops).unwrap_or(usize::MAX);
        let truncated = counts.bids > bids.len() as u64
            || counts.asks > asks.len() as u64
            || counts.stops > all_stops.len() as u64;
        let stops = all_stops;

        Ok(FullBookResponse {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            product: self.product,
            market_seq: sequence,
            counts: BookCounts {
                bids: bids_total,
                asks: asks_total,
                stops: stops_total,
            },
            bids,
            asks,
            stops,
            depth: DepthState {
                bids: depth_state.bids,
                asks: depth_state.asks,
            },
            freeze,
            truncated,
        })
    }

    /// Reads one match-event page, optionally long-polling at the tail.
    ///
    /// `wait_ms` is the engine's bounded long-poll (0..=1000). The private
    /// events socket uses 1000 so an idle target keeps one request in flight
    /// instead of repeating the same short poll.
    pub async fn events_with_wait(
        &self,
        after: Option<EventId>,
        limit: usize,
        wait_ms: u64,
    ) -> Result<EventsPage, ApiError> {
        let page = self.client.events(after, limit, wait_ms).await?;
        Ok(EventsPage {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            product: self.product,
            events: page.events,
            next_after: page.next_after,
            oldest_event_id: page.oldest_event_id,
            last_event_id: page.last_event_id,
            has_more: page.has_more,
        })
    }

    /// Serialized `/api/v1/events` page. `wait_ms=0` polls share one cached
    /// page/serialization for the short poll-coalescing window; long-polls
    /// bypass the cache and serialize their one response directly.
    pub async fn events_json_with_wait(
        &self,
        after: Option<EventId>,
        limit: usize,
        wait_ms: u64,
    ) -> Result<Bytes, ApiError> {
        if wait_ms > 0 {
            let page = self.events_with_wait(after, limit, wait_ms).await?;
            return serde_json::to_vec(&page)
                .map(Bytes::from)
                .map_err(|error| ApiError::decode(format!("events json: {error}")));
        }
        let key = (after.map(|event| (event.log_index, event.ordinal)), limit);
        let slot = {
            let mut map = self
                .events_json_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if map.len() >= MAX_EVENTS_JSON_CACHE_ENTRIES && !map.contains_key(&key) {
                map.clear();
            }
            map.entry(key)
                .or_insert_with(|| Arc::new(AsyncMutex::new(None)))
                .clone()
        };
        let mut guard = slot.lock().await;
        if let Some(cached) = guard.as_ref()
            && cached.fetched_at.elapsed() < EVENTS_JSON_CACHE_TTL
        {
            return Ok(cached.bytes.clone());
        }
        let page = self.events_with_wait(after, limit, 0).await?;
        let bytes = Bytes::from(
            serde_json::to_vec(&page)
                .map_err(|error| ApiError::decode(format!("events json: {error}")))?,
        );
        *guard = Some(CachedEventsJson {
            fetched_at: Instant::now(),
            bytes: bytes.clone(),
        });
        Ok(bytes)
    }

    pub async fn place(&self, ticket: PlaceTicket) -> Result<PlaceOutcome, ApiError> {
        self.reject_options_mutation()?;
        self.ensure_market_open()?;
        if self.perp.is_some() {
            return self.place_perp(ticket).await;
        }
        if self.delivery.is_some() {
            return self.place_delivery(ticket).await;
        }
        if self.ledger.is_some() {
            return self.place_ledger(ticket).await;
        }
        let product = self.product;
        let leverage = ticket.leverage.unwrap_or(1);
        let symbol: SymbolConfig = self.symbol_config_cached().await?;
        validate_product(&symbol, product, leverage)?;
        let order = ticket.build_order(symbol.symbol_id)?;
        if order.volume_unit == VolumeUnit::Base {
            validate_spot_order_terms(&symbol, order.price, order.volume)?;
        }
        let result = self
            .write(MatchEngineRequest::Place {
                order,
                client_order_id: ticket.client_order_id,
            })
            .await?;
        if result.error.is_none() {
            self.remember_leverage(result.sequence, leverage);
        }
        Ok(PlaceOutcome::Accepted(result))
    }

    /// Batch placement for every ledger-enforced product. Spot reserves all
    /// intents in one ledger `SubmitBatch` entry, submits one engine `Batch`
    /// entry inline and binds every resting sequence with one ledger
    /// `BindOrders` entry. Perp and delivery use the same one-RPC reservation
    /// and one engine `Batch`/batched bind path on their own ledgers.
    pub async fn place_batch(
        &self,
        tickets: Vec<PlaceTicket>,
    ) -> Result<PlaceBatchOutcome, ApiError> {
        self.reject_options_mutation()?;
        self.ensure_market_open()?;
        if tickets.is_empty() {
            return Err(ApiError::bad_request(
                "batch must contain at least one order",
            ));
        }
        if tickets.len() > MAX_PLACE_BATCH {
            return Err(ApiError::bad_request(format!(
                "batch must contain at most {MAX_PLACE_BATCH} orders"
            )));
        }
        let mut client_ids = std::collections::HashSet::new();
        for ticket in &tickets {
            if !ticket.target.is_empty() && ticket.target != self.id {
                return Err(ApiError::bad_request(
                    "every order in a batch must name the same target",
                ));
            }
            if let Some(client_id) = ticket.client_order_id.as_deref()
                && !client_ids.insert(client_id)
            {
                return Err(ApiError::bad_request("duplicate client_order_id in batch"));
            }
        }
        if self.perp.is_some() {
            return self.place_perp_batch(tickets).await;
        }
        if self.delivery.is_some() {
            return self.place_delivery_batch(tickets).await;
        }
        if self.ledger.is_none() {
            return Err(ApiError::bad_request(
                "batch placement requires ledger enforcement",
            ));
        }
        let product = self.product;
        let symbol: SymbolConfig = self.symbol_config_cached().await?;
        let ledger = self.ledger.as_ref().expect("ledger checked");

        let mut prepared = Vec::with_capacity(tickets.len());
        for ticket in tickets {
            let leverage = ticket.leverage.unwrap_or(1);
            validate_product(&symbol, product, leverage)?;
            let order = ticket.build_order(symbol.symbol_id)?;
            let wait_ms = ticket
                .wait_ms
                .unwrap_or(self.order_wait.as_millis() as u64)
                .min(MAX_ORDER_WAIT_MS);
            prepared.push((ticket, order, wait_ms));
        }

        // Build every reservation command first, then commit the whole batch
        // in one ledger `SubmitBatch` RPC. The ledger applies the commands in
        // order in one Raft entry, so a batch does not serialize in the BFF or
        // pay one fsync per intent.
        let reserved: Vec<Result<(Order, LedgerCommand, u64), ApiError>> =
            futures::future::join_all(prepared.into_iter().map(|(ticket, order, wait_ms)| {
                let symbol = &symbol;
                async move {
                    let fallback = if Self::needs_market_reference(&order) {
                        self.market_reference_price(&order, symbol).await?
                    } else {
                        None
                    };
                    let leverage = ticket.leverage.unwrap_or(1);
                    let economics = estimate_ticket_economics(
                        &order, symbol, fallback, product, leverage,
                    )
                    .ok_or_else(|| {
                        ApiError::bad_request(
                            "ledger enforcement needs a reference price and sufficient ticket data",
                        )
                    })?;
                    let command = ledger.place_command(
                        ticket.user_id,
                        ticket.client_order_id.as_deref(),
                        &order,
                        symbol,
                        &economics,
                        product,
                    )?;
                    Ok::<_, ApiError>((order, command, wait_ms))
                }
            }))
            .await;

        let mut prepared = Vec::with_capacity(reserved.len());
        let mut first_error = None;
        for (index, item) in reserved.into_iter().enumerate() {
            match item {
                Ok(item) => prepared.push(item),
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some((index, error));
                    }
                }
            }
        }
        if let Some((index, mut error)) = first_error {
            error.message = format!("batch item {index}: {}", error.message);
            return Err(error);
        }

        let mut orders = Vec::with_capacity(prepared.len());
        let mut commands = Vec::with_capacity(prepared.len());
        for (order, command, wait_ms) in prepared {
            orders.push((order, wait_ms));
            commands.push(command);
        }
        let responses = ledger.place_intents(&commands).await?;
        self.invalidate_caches().await;

        let mut ready = Vec::with_capacity(responses.len());
        let mut first_error = None;
        for (index, ((order, wait_ms), response)) in orders.into_iter().zip(responses).enumerate() {
            match response {
                Ok(intent) if intent.state == OrderState::PendingSubmit => {
                    ready.push((order, wait_ms, intent));
                }
                Ok(intent) => {
                    if first_error.is_none() {
                        first_error = Some((
                            index,
                            ApiError::conflict(
                                "intent_exists",
                                format!(
                                    "intent {} is already {}",
                                    intent.order_id,
                                    intent.state.as_str()
                                ),
                            ),
                        ));
                    }
                }
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some((index, error));
                    }
                }
            }
        }
        if let Some((index, mut error)) = first_error {
            let rejected: Vec<u128> = ready.iter().map(|(_, _, intent)| intent.order_id).collect();
            let _ = ledger.reject_intents(&rejected).await;
            error.message = format!("batch item {index}: {}", error.message);
            return Err(error);
        }

        if self.order_entry == OrderEntryMode::Ledger {
            if ready.iter().all(|(_, wait_ms, _)| *wait_ms == 0) {
                let results = ready
                    .into_iter()
                    .map(|(_, _, intent)| BatchOrderResult {
                        intent_id: intent.order_id.to_string(),
                        result: self.ledger_pending_result(intent.order_id, None, "pending_submit"),
                    })
                    .collect();
                return Ok(PlaceBatchOutcome {
                    schema_version: SCHEMA_VERSION,
                    target: self.public_id(),
                    product,
                    results,
                    bind_error: Some(
                        "intents are durable; the dispatcher submits them asynchronously"
                            .to_string(),
                    ),
                });
            }
            // The dispatcher submits each reserved intent. Wait for all of
            // them, but keep the batch response shape: an item that is still
            // pending reports its intent id and state, and the client polls
            // `/demo/api/orders/{id}`.
            let waits: Vec<(u128, Duration)> = ready
                .iter()
                .map(|(_, wait_ms, intent)| (intent.order_id, Duration::from_millis(*wait_ms)))
                .collect();
            let views = ledger.wait_for_submits(&waits).await;
            let mut results = Vec::with_capacity(ready.len());
            let mut pending = Vec::new();
            for ((_, _, intent), view) in ready.into_iter().zip(views) {
                let item = match view {
                    Ok(view) => {
                        if (view.submit == OutboxState::Pending
                            && view.order.state == OrderState::PendingSubmit)
                            || view.order.state == OrderState::Unknown
                        {
                            pending.push(intent.order_id);
                        }
                        self.ledger_result(&intent, &view)
                    }
                    Err(error) => self.ledger_error_result(&intent, error.message),
                };
                results.push(BatchOrderResult {
                    intent_id: intent.order_id.to_string(),
                    result: item,
                });
            }
            let bind_error = (!pending.is_empty()).then(|| {
                format!(
                    "{} intent(s) are still pending; poll /api/v1/orders/{{intent_id}}",
                    pending.len()
                )
            });
            return Ok(PlaceBatchOutcome {
                schema_version: SCHEMA_VERSION,
                target: self.public_id(),
                product,
                results,
                bind_error,
            });
        }

        let requests: Vec<MatchEngineRequest> = ready
            .iter()
            .map(|(order, _, intent)| MatchEngineRequest::Place {
                order: *order,
                client_order_id: Some(format!("intent:{}", intent.order_id)),
            })
            .collect();
        let result = self
            .write_raw(MatchEngineRequest::Batch { requests })
            .await?;
        if let Some(error) = &result.response.error {
            for (_, _, intent) in &ready {
                let _ = ledger.reject(intent.order_id).await;
            }
            return Err(ApiError::bad_request(format!(
                "engine rejected the batch: {error}"
            )));
        }
        let log_index = result.log_index;
        let mut sub_responses = result.response.batch;
        if sub_responses.len() != ready.len() {
            // The engine may have applied the batch; do not release the holds.
            // The outbox dispatcher recovers the binds after the grace.
            return Err(ApiError::unavailable(
                "engine batch response did not match the request count",
            ));
        }

        let mut binds = Vec::new();
        let mut results = Vec::with_capacity(ready.len());
        let mut finish_error = None;
        for ((order, _, intent), sub) in ready.into_iter().zip(sub_responses.drain(..)) {
            let sequence = sub.sequence;
            let rejected = sequence.is_some_and(|sequence| {
                sub.events.iter().any(|event| {
                    event.kind == MatchEventKind::Rejected && event.order_sequence == sequence
                })
            });
            let terminal = sequence.and_then(|sequence| {
                terminal_without_fill(&sub.events, sequence).map(|kind| (sequence, kind))
            });
            let mut item_state = None;
            if sub.error.is_some() || rejected {
                if let Err(error) = ledger.reject(intent.order_id).await {
                    finish_error = Some(error.message);
                }
                item_state = Some(OrderState::Rejected);
            } else if let Some((sequence, kind)) = terminal {
                // Same terminal/bind race as the single-order path. Record the
                // sequence and finish in one ledger entry; a fill still binds
                // through the normal path so the ingestor can settle it.
                let state = match kind {
                    MatchEventKind::Cancelled => OrderState::Cancelled,
                    MatchEventKind::Expired => OrderState::Expired,
                    _ => unreachable!("terminal_without_fill returns only terminal kinds"),
                };
                if let Err(error) = ledger
                    .bind_and_finish(intent.order_id, sequence, state)
                    .await
                {
                    finish_error = Some(error.message);
                } else {
                    item_state = Some(state);
                }
            } else if let Some(sequence) = sequence {
                binds.push((intent.order_id, sequence));
                item_state = Some(OrderState::Open);
            }
            let status = engine_response_status(
                WriteKind::Place {
                    volume: order.volume,
                },
                &sub,
            );
            let mut item = order_result(
                EngineWriteResult {
                    log_index,
                    response: sub,
                },
                &self.id,
                product,
                status,
            );
            item.state = item_state.map(|state| state.as_str().to_string());
            results.push(BatchOrderResult {
                intent_id: intent.order_id.to_string(),
                result: item,
            });
        }

        let bind_error = if binds.is_empty() {
            finish_error
        } else {
            match ledger.bind_orders(&binds).await {
                Ok(()) => finish_error,
                Err(error) => Some(error.message),
            }
        };
        Ok(PlaceBatchOutcome {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            product,
            results,
            bind_error,
        })
    }

    fn batch_pending_result(
        &self,
        intent_id: u128,
        state: &str,
        error: Option<String>,
        client_order_id: Option<String>,
    ) -> OrderResult {
        OrderResult {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            product: self.product,
            sequence: None,
            log_index: 0,
            events: Vec::new(),
            events_truncated: false,
            error,
            intent_id: Some(intent_id.to_string()),
            state: Some(state.to_string()),
            status: lifecycle_status(state, false, false),
            client_order_id,
            price: None,
            orig_qty: None,
            executed_qty: None,
        }
    }

    /// Batch perp placement: one `SubmitBatch` reserves every intent, then the
    /// ledger mode waits per intent for the dispatcher while the inline mode
    /// writes one engine `Batch` and binds every resting sequence in one
    /// ledger batch.
    async fn place_perp_batch(
        &self,
        tickets: Vec<PlaceTicket>,
    ) -> Result<PlaceBatchOutcome, ApiError> {
        let perp = self.perp.as_ref().expect("perp checked");
        let Some(spec) = perp.instrument().await? else {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "perp_instrument_missing",
                format!(
                    "perp instrument {} is not configured on the ledger",
                    perp.instrument_id()
                ),
            ));
        };
        if spec.target != perp.target() {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "perp_target_mismatch",
                format!(
                    "perp instrument {} targets {} but the BFF is configured for {}",
                    perp.instrument_id(),
                    spec.target,
                    perp.target()
                ),
            ));
        }
        let symbol: SymbolConfig = self.symbol_config_cached().await?;
        let mut prepared: Vec<(crate::perp_flow::PerpPlaceRequest, u64)> =
            Vec::with_capacity(tickets.len());
        for (index, ticket) in tickets.into_iter().enumerate() {
            let wait_ms = ticket
                .wait_ms
                .unwrap_or(self.order_wait.as_millis() as u64)
                .min(MAX_ORDER_WAIT_MS);
            let prepared_item = async {
                if ticket.volume_unit != VolumeUnit::Base {
                    return Err(ApiError::bad_request(
                        "perp orders use base volume; set volume_unit=base",
                    ));
                }
                if ticket.stop_price.is_some_and(|price| price > Fixed::ZERO) {
                    return Err(ApiError::bad_request(
                        "perp stop orders are not supported yet; use a reduce-only close",
                    ));
                }
                if ticket
                    .display_volume
                    .is_some_and(|volume| volume > Fixed::ZERO)
                {
                    return Err(ApiError::bad_request(
                        "perp iceberg orders are not supported yet",
                    ));
                }
                let leverage = ticket.leverage.unwrap_or(1);
                validate_product(&symbol, Product::Perpetual, leverage)?;
                let order = ticket.build_order(symbol.symbol_id)?;
                validate_order_shape(&spec, &order)?;
                perp.guard_order(&spec, &order, ticket.reduce_only).await?;
                let fallback_price = if Self::needs_market_reference(&order) {
                    self.market_reference_price(&order, &symbol).await?
                } else {
                    None
                };
                let economics = estimate_ticket_economics(
                    &order,
                    &symbol,
                    fallback_price,
                    Product::Perpetual,
                    leverage,
                )
                .ok_or_else(|| {
                    ApiError::bad_request(
                        "perp placement needs a reference price and sufficient ticket data",
                    )
                })?;
                Ok::<_, ApiError>((
                    crate::perp_flow::PerpPlaceRequest {
                        user: ticket.user_id,
                        client_order_id: ticket.client_order_id,
                        order,
                        economics,
                        leverage,
                        reduce_only: ticket.reduce_only,
                    },
                    wait_ms,
                ))
            }
            .await
            .map_err(|error| batch_item_error(index, error))?;
            prepared.push(prepared_item);
        }
        let requests: Vec<crate::perp_flow::PerpPlaceRequest> = prepared
            .iter()
            .map(|(request, _)| request.clone())
            .collect();
        let responses = perp.place_intents_batch(&requests).await?;
        if responses.len() != prepared.len() {
            return Err(ApiError::decode(format!(
                "perp batch returned {} results for {} tickets",
                responses.len(),
                prepared.len()
            )));
        }
        let mut intents: Vec<Option<crate::perp_flow::PerpIntent>> =
            Vec::with_capacity(responses.len());
        let mut first_error = None;
        for (index, response) in responses.into_iter().enumerate() {
            match response {
                Ok(intent) => intents.push(Some(intent)),
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some((index, error));
                    }
                    intents.push(None);
                }
            }
        }
        if let Some((index, error)) = first_error {
            let reserved: Vec<u128> = intents
                .iter()
                .flatten()
                .filter(|intent| {
                    intent.state == matchengine_perp_ledger::types::OrderState::PendingSubmit
                })
                .map(|intent| intent.order_id)
                .collect();
            if !reserved.is_empty() {
                let _ = perp.reject_intents(&reserved).await;
            }
            self.invalidate_caches().await;
            return Err(batch_item_error(index, error));
        }
        self.invalidate_caches().await;

        let mut results: Vec<Option<BatchOrderResult>> =
            (0..prepared.len()).map(|_| None).collect();
        let mut pending_indices = Vec::new();
        for (index, intent) in intents.into_iter().enumerate() {
            let Some(intent) = intent else {
                continue;
            };
            let request = &prepared[index].0;
            if intent.state != matchengine_perp_ledger::types::OrderState::PendingSubmit {
                let result = match perp.order(intent.order_id).await? {
                    Some(view)
                        if view.order.engine_sequence.is_some()
                            || view.order.state.is_terminal() =>
                    {
                        if !view.order.state.is_terminal() {
                            self.remember_leverage(view.order.engine_sequence, request.leverage);
                        }
                        self.perp_result(&intent, &view)
                    }
                    _ => self.batch_pending_result(
                        intent.order_id,
                        intent.state.as_str(),
                        None,
                        request.client_order_id.clone(),
                    ),
                };
                results[index] = Some(BatchOrderResult {
                    intent_id: intent.order_id.to_string(),
                    result,
                });
                continue;
            }
            pending_indices.push((index, intent));
        }

        let mut bind_error = None;
        if self.order_entry == OrderEntryMode::Ledger {
            let waits: Vec<(u128, Duration)> = pending_indices
                .iter()
                .map(|(index, intent)| (intent.order_id, Duration::from_millis(prepared[*index].1)))
                .collect();
            let settled = perp.wait_for_submits(&waits).await;
            let mut pending_count = 0usize;
            for ((index, intent), outcome) in pending_indices.into_iter().zip(settled) {
                let request = &prepared[index].0;
                let result = match outcome {
                    Ok(Some(view))
                        if view.order.engine_sequence.is_some()
                            || view.order.state.is_terminal() =>
                    {
                        if !view.order.state.is_terminal() {
                            self.remember_leverage(view.order.engine_sequence, request.leverage);
                        }
                        self.perp_result(&intent, &view)
                    }
                    Ok(_) => {
                        pending_count += 1;
                        self.batch_pending_result(
                            intent.order_id,
                            "pending_submit",
                            None,
                            request.client_order_id.clone(),
                        )
                    }
                    Err(error) => {
                        pending_count += 1;
                        self.batch_pending_result(
                            intent.order_id,
                            "unknown",
                            Some(error.message),
                            request.client_order_id.clone(),
                        )
                    }
                };
                results[index] = Some(BatchOrderResult {
                    intent_id: intent.order_id.to_string(),
                    result,
                });
            }
            if pending_count > 0 {
                bind_error = Some(format!(
                    "{pending_count} intent(s) are still pending; poll /api/v1/orders/{{intent_id}}"
                ));
            }
        } else if !pending_indices.is_empty() {
            let mut inline_items = Vec::with_capacity(pending_indices.len());
            let mut engine_requests = Vec::with_capacity(pending_indices.len());
            for (index, intent) in pending_indices {
                let request = &requests[index];
                engine_requests.push(MatchEngineRequest::Place {
                    order: request.order,
                    client_order_id: Some(format!("perp-intent:{}", intent.order_id)),
                });
                inline_items.push((index, intent));
            }
            let engine_result = self
                .write_raw(MatchEngineRequest::Batch {
                    requests: engine_requests,
                })
                .await?;
            if let Some(error) = &engine_result.response.error {
                let ids: Vec<u128> = inline_items
                    .iter()
                    .map(|(_, intent)| intent.order_id)
                    .collect();
                let _ = perp.reject_intents(&ids).await;
                self.invalidate_caches().await;
                return Err(ApiError::bad_request(format!(
                    "engine rejected the batch: {error}"
                )));
            }
            let log_index = engine_result.log_index;
            let mut sub_responses = engine_result.response.batch;
            if sub_responses.len() != inline_items.len() {
                return Err(ApiError::unavailable(
                    "engine batch response did not match the request count",
                ));
            }
            let mut binds = Vec::new();
            let mut reject_ids = Vec::new();
            let mut cancel_ids = Vec::new();
            let mut finish_error = None;
            for ((index, intent), sub_response) in
                inline_items.into_iter().zip(sub_responses.drain(..))
            {
                let request = &prepared[index].0;
                let sequence = sub_response.sequence;
                let rejected_event = sequence.is_some_and(|sequence| {
                    sub_response.events.iter().any(|event| {
                        event.kind == MatchEventKind::Rejected && event.order_sequence == sequence
                    })
                });
                let terminal = sequence
                    .and_then(|sequence| terminal_without_fill(&sub_response.events, sequence));
                let status = engine_response_status(
                    WriteKind::Place {
                        volume: request.order.volume,
                    },
                    &sub_response,
                );
                let mut item = order_result(
                    EngineWriteResult {
                        log_index,
                        response: sub_response,
                    },
                    &self.id,
                    Product::Perpetual,
                    status,
                );
                item.intent_id = Some(intent.order_id.to_string());
                item.client_order_id = request.client_order_id.clone();
                if item.error.is_some() || rejected_event || sequence.is_none() {
                    item.state = Some(
                        if rejected_event {
                            "rejected"
                        } else {
                            "pending_submit"
                        }
                        .to_string(),
                    );
                    if rejected_event {
                        item.status = "REJECTED".to_string();
                        item.error = Some("engine rejected the order".to_string());
                    }
                    reject_ids.push(intent.order_id);
                } else if let (Some(_sequence), Some(kind)) = (sequence, terminal) {
                    let state = match kind {
                        MatchEventKind::Cancelled => OrderState::Cancelled.as_str(),
                        MatchEventKind::Expired => OrderState::Expired.as_str(),
                        _ => "terminal",
                    };
                    item.state = Some(state.to_string());
                    cancel_ids.push(intent.order_id);
                } else if let Some(sequence) = sequence {
                    binds.push((intent.order_id, sequence));
                    item.state = Some(OrderState::Open.as_str().to_string());
                    self.remember_leverage(Some(sequence), request.leverage);
                }
                results[index] = Some(BatchOrderResult {
                    intent_id: intent.order_id.to_string(),
                    result: item,
                });
            }
            if !reject_ids.is_empty()
                && let Err(error) = perp.reject_intents(&reject_ids).await
            {
                finish_error = Some(error.message);
            }
            if !cancel_ids.is_empty()
                && let Err(error) = perp.cancel_orders(&cancel_ids).await
            {
                finish_error = Some(error.message);
            }
            if !binds.is_empty() {
                match perp.bind_orders(&binds).await {
                    Ok(items) => {
                        for ((order_id, _), outcome) in binds.iter().zip(items) {
                            if let Err(error) = outcome {
                                if let Some(index) = results.iter().position(|item| {
                                    item.as_ref()
                                        .is_some_and(|item| item.intent_id == order_id.to_string())
                                }) && let Some(item) = results[index].as_mut()
                                {
                                    item.result.error = Some(error.message);
                                    item.result.state = Some("bind_pending".to_string());
                                }
                                if finish_error.is_none() {
                                    finish_error = Some("perp batch bind failed".to_string());
                                }
                            }
                        }
                    }
                    Err(error) => finish_error = Some(error.message),
                }
            }
            bind_error = finish_error;
        }
        let results = results
            .into_iter()
            .map(|item| {
                item.unwrap_or_else(|| BatchOrderResult {
                    intent_id: String::new(),
                    result: self.batch_pending_result(0, "unknown", None, None),
                })
            })
            .collect();
        Ok(PlaceBatchOutcome {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            product: Product::Perpetual,
            results,
            bind_error,
        })
    }

    /// Batch inverse-delivery placement (same ledger batch and inline engine
    /// `Batch` contract as perp placement).
    async fn place_delivery_batch(
        &self,
        tickets: Vec<PlaceTicket>,
    ) -> Result<PlaceBatchOutcome, ApiError> {
        let delivery = self.delivery.as_ref().expect("delivery checked");
        let Some(spec) = delivery.contract().await? else {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "delivery_contract_missing",
                format!(
                    "delivery contract {} is not configured on the ledger",
                    delivery.contract_id()
                ),
            ));
        };
        if spec.target != delivery.target() {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "delivery_target_mismatch",
                format!(
                    "delivery contract {} targets {} but the BFF is configured for {}",
                    delivery.contract_id(),
                    spec.target,
                    delivery.target()
                ),
            ));
        }
        let symbol: SymbolConfig = self.symbol_config_cached().await?;
        let mut prepared: Vec<(crate::delivery_flow::DeliveryPlaceRequest, u64)> =
            Vec::with_capacity(tickets.len());
        for (index, ticket) in tickets.into_iter().enumerate() {
            let wait_ms = ticket
                .wait_ms
                .unwrap_or(self.order_wait.as_millis() as u64)
                .min(MAX_ORDER_WAIT_MS);
            let prepared_item = async {
                if ticket.volume_unit != VolumeUnit::Base {
                    return Err(ApiError::bad_request(
                        "delivery orders use contract volume; set volume_unit=base",
                    ));
                }
                if ticket.stop_price.is_some_and(|price| price > Fixed::ZERO) {
                    return Err(ApiError::bad_request(
                        "delivery stop orders are not supported yet; use a reduce-only close",
                    ));
                }
                if ticket
                    .display_volume
                    .is_some_and(|volume| volume > Fixed::ZERO)
                {
                    return Err(ApiError::bad_request(
                        "delivery iceberg orders are not supported yet",
                    ));
                }
                let leverage = ticket.leverage.unwrap_or(1);
                if leverage == 0 || leverage > spec.max_leverage {
                    return Err(ApiError::bad_request(format!(
                        "delivery leverage must be between 1 and {}",
                        spec.max_leverage
                    )));
                }
                validate_product(&symbol, Product::Delivery, leverage)?;
                let order = ticket.build_order(symbol.symbol_id)?;
                validate_delivery_order_shape(&spec, &order)?;
                delivery
                    .guard_order(&spec, &order, ticket.reduce_only)
                    .await?;
                let fallback_price = if Self::needs_market_reference(&order) {
                    self.market_reference_price(&order, &symbol).await?
                } else {
                    None
                };
                let economics = estimate_delivery_contract_ticket_economics(
                    &order,
                    &symbol,
                    fallback_price,
                    spec.contract_multiplier,
                    leverage,
                    ticket.reduce_only,
                    spec.maker_fee_rate.max(spec.taker_fee_rate),
                )
                .ok_or_else(|| {
                    ApiError::bad_request(
                        "delivery placement needs a reference price and sufficient ticket data",
                    )
                })?;
                Ok::<_, ApiError>((
                    crate::delivery_flow::DeliveryPlaceRequest {
                        user: ticket.user_id,
                        client_order_id: ticket.client_order_id,
                        order,
                        economics,
                        leverage,
                        reduce_only: ticket.reduce_only,
                    },
                    wait_ms,
                ))
            }
            .await
            .map_err(|error| batch_item_error(index, error))?;
            prepared.push(prepared_item);
        }
        let requests: Vec<crate::delivery_flow::DeliveryPlaceRequest> = prepared
            .iter()
            .map(|(request, _)| request.clone())
            .collect();
        let responses = delivery.place_intents_batch(&requests).await?;
        if responses.len() != prepared.len() {
            return Err(ApiError::decode(format!(
                "delivery batch returned {} results for {} tickets",
                responses.len(),
                prepared.len()
            )));
        }
        let mut intents: Vec<Option<crate::delivery_flow::DeliveryIntent>> =
            Vec::with_capacity(responses.len());
        let mut first_error = None;
        for (index, response) in responses.into_iter().enumerate() {
            match response {
                Ok(intent) => intents.push(Some(intent)),
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some((index, error));
                    }
                    intents.push(None);
                }
            }
        }
        if let Some((index, error)) = first_error {
            let reserved: Vec<u128> = intents
                .iter()
                .flatten()
                .filter(|intent| {
                    intent.state == matchengine_delivery_ledger::types::OrderState::PendingSubmit
                })
                .map(|intent| intent.order_id)
                .collect();
            if !reserved.is_empty() {
                let _ = delivery.reject_intents(&reserved).await;
            }
            self.invalidate_caches().await;
            return Err(batch_item_error(index, error));
        }
        self.invalidate_caches().await;

        let mut results: Vec<Option<BatchOrderResult>> =
            (0..prepared.len()).map(|_| None).collect();
        let mut pending_indices = Vec::new();
        for (index, intent) in intents.into_iter().enumerate() {
            let Some(intent) = intent else {
                continue;
            };
            let request = &prepared[index].0;
            if intent.state != matchengine_delivery_ledger::types::OrderState::PendingSubmit {
                let result = match delivery.order(intent.order_id).await? {
                    Some(view)
                        if view.order.engine_sequence.is_some()
                            || view.order.state.is_terminal() =>
                    {
                        if !view.order.state.is_terminal() {
                            self.remember_leverage(view.order.engine_sequence, request.leverage);
                        }
                        self.delivery_result_from_view(&view)
                    }
                    _ => self.batch_pending_result(
                        intent.order_id,
                        intent.state.as_str(),
                        None,
                        request.client_order_id.clone(),
                    ),
                };
                results[index] = Some(BatchOrderResult {
                    intent_id: intent.order_id.to_string(),
                    result,
                });
                continue;
            }
            pending_indices.push((index, intent));
        }

        let mut bind_error = None;
        if self.order_entry == OrderEntryMode::Ledger {
            let waits: Vec<(u128, Duration)> = pending_indices
                .iter()
                .map(|(index, intent)| (intent.order_id, Duration::from_millis(prepared[*index].1)))
                .collect();
            let settled = delivery.wait_for_submits(&waits).await;
            let mut pending_count = 0usize;
            for ((index, intent), outcome) in pending_indices.into_iter().zip(settled) {
                let request = &prepared[index].0;
                let result = match outcome {
                    Ok(Some(view))
                        if view.order.engine_sequence.is_some()
                            || view.order.state.is_terminal() =>
                    {
                        if !view.order.state.is_terminal() {
                            self.remember_leverage(view.order.engine_sequence, request.leverage);
                        }
                        self.delivery_result_from_view(&view)
                    }
                    Ok(_) => {
                        pending_count += 1;
                        self.batch_pending_result(
                            intent.order_id,
                            "pending_submit",
                            None,
                            request.client_order_id.clone(),
                        )
                    }
                    Err(error) => {
                        pending_count += 1;
                        self.batch_pending_result(
                            intent.order_id,
                            "unknown",
                            Some(error.message),
                            request.client_order_id.clone(),
                        )
                    }
                };
                results[index] = Some(BatchOrderResult {
                    intent_id: intent.order_id.to_string(),
                    result,
                });
            }
            if pending_count > 0 {
                bind_error = Some(format!(
                    "{pending_count} intent(s) are still pending; poll /api/v1/orders/{{intent_id}}"
                ));
            }
        } else if !pending_indices.is_empty() {
            let mut inline_items = Vec::with_capacity(pending_indices.len());
            let mut engine_requests = Vec::with_capacity(pending_indices.len());
            for (index, intent) in pending_indices {
                let request = &requests[index];
                engine_requests.push(MatchEngineRequest::Place {
                    order: request.order,
                    client_order_id: Some(format!("delivery-intent:{}", intent.order_id)),
                });
                inline_items.push((index, intent));
            }
            let engine_result = self
                .write_raw(MatchEngineRequest::Batch {
                    requests: engine_requests,
                })
                .await?;
            if let Some(error) = &engine_result.response.error {
                let ids: Vec<u128> = inline_items
                    .iter()
                    .map(|(_, intent)| intent.order_id)
                    .collect();
                let _ = delivery.reject_intents(&ids).await;
                self.invalidate_caches().await;
                return Err(ApiError::bad_request(format!(
                    "engine rejected the batch: {error}"
                )));
            }
            let log_index = engine_result.log_index;
            let mut sub_responses = engine_result.response.batch;
            if sub_responses.len() != inline_items.len() {
                return Err(ApiError::unavailable(
                    "engine batch response did not match the request count",
                ));
            }
            let mut binds = Vec::new();
            let mut reject_ids = Vec::new();
            let mut cancel_ids = Vec::new();
            let mut finish_error = None;
            for ((index, intent), sub_response) in
                inline_items.into_iter().zip(sub_responses.drain(..))
            {
                let request = &prepared[index].0;
                let sequence = sub_response.sequence;
                let rejected_event = sequence.is_some_and(|sequence| {
                    sub_response.events.iter().any(|event| {
                        event.kind == MatchEventKind::Rejected && event.order_sequence == sequence
                    })
                });
                let terminal = sequence
                    .and_then(|sequence| terminal_without_fill(&sub_response.events, sequence));
                let status = engine_response_status(
                    WriteKind::Place {
                        volume: request.order.volume,
                    },
                    &sub_response,
                );
                let mut item = order_result(
                    EngineWriteResult {
                        log_index,
                        response: sub_response,
                    },
                    &self.id,
                    Product::Delivery,
                    status,
                );
                item.intent_id = Some(intent.order_id.to_string());
                item.client_order_id = request.client_order_id.clone();
                if item.error.is_some() || rejected_event || sequence.is_none() {
                    item.state = Some(
                        if rejected_event {
                            "rejected"
                        } else {
                            "pending_submit"
                        }
                        .to_string(),
                    );
                    if rejected_event {
                        item.status = "REJECTED".to_string();
                        item.error = Some("engine rejected the order".to_string());
                    }
                    reject_ids.push(intent.order_id);
                } else if let (Some(_sequence), Some(kind)) = (sequence, terminal) {
                    let state = match kind {
                        MatchEventKind::Cancelled => OrderState::Cancelled.as_str(),
                        MatchEventKind::Expired => OrderState::Expired.as_str(),
                        _ => "terminal",
                    };
                    item.state = Some(state.to_string());
                    cancel_ids.push(intent.order_id);
                } else if let Some(sequence) = sequence {
                    binds.push((intent.order_id, sequence));
                    item.state = Some(OrderState::Open.as_str().to_string());
                    self.remember_leverage(Some(sequence), request.leverage);
                }
                results[index] = Some(BatchOrderResult {
                    intent_id: intent.order_id.to_string(),
                    result: item,
                });
            }
            if !reject_ids.is_empty()
                && let Err(error) = delivery.reject_intents(&reject_ids).await
            {
                finish_error = Some(error.message);
            }
            if !cancel_ids.is_empty()
                && let Err(error) = delivery.cancel_orders(&cancel_ids).await
            {
                finish_error = Some(error.message);
            }
            if !binds.is_empty() {
                match delivery.bind_orders(&binds).await {
                    Ok(items) => {
                        for ((order_id, _), outcome) in binds.iter().zip(items) {
                            if let Err(error) = outcome {
                                if let Some(index) = results.iter().position(|item| {
                                    item.as_ref()
                                        .is_some_and(|item| item.intent_id == order_id.to_string())
                                }) && let Some(item) = results[index].as_mut()
                                {
                                    item.result.error = Some(error.message);
                                    item.result.state = Some("bind_pending".to_string());
                                }
                                if finish_error.is_none() {
                                    finish_error = Some("delivery batch bind failed".to_string());
                                }
                            }
                        }
                    }
                    Err(error) => finish_error = Some(error.message),
                }
            }
            bind_error = finish_error;
        }
        let results = results
            .into_iter()
            .map(|item| {
                item.unwrap_or_else(|| BatchOrderResult {
                    intent_id: String::new(),
                    result: self.batch_pending_result(0, "unknown", None, None),
                })
            })
            .collect();
        Ok(PlaceBatchOutcome {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            product: Product::Delivery,
            results,
            bind_error,
        })
    }

    /// Create a durable mark-price TP/SL conditional. This is a ledger-only
    /// write: the BFF reserves the hold and returns immediately; `perp-mark
    /// --trigger` submits the engine order when the trigger crosses.
    async fn place_perp_conditional(
        &self,
        ticket: ConditionalTicket,
    ) -> Result<PerpConditionalOutcome, ApiError> {
        if self.delivery.is_some() {
            return self.place_delivery_conditional(ticket).await;
        }
        let perp = self.perp.as_ref().expect("perp checked");
        let Some(spec) = perp.instrument().await? else {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "perp_instrument_missing",
                format!(
                    "perp instrument {} is not configured on the ledger",
                    perp.instrument_id()
                ),
            ));
        };
        if spec.target != perp.target() {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "perp_target_mismatch",
                format!(
                    "perp instrument {} targets {} but the BFF is configured for {}",
                    perp.instrument_id(),
                    spec.target,
                    perp.target()
                ),
            ));
        }
        let leverage = ticket.leverage.unwrap_or(1);
        let trigger_kind = parse_trigger_kind(&ticket.trigger_kind)?;
        let symbol: SymbolConfig = self.symbol_config_cached().await?;
        validate_product(&symbol, Product::Perpetual, leverage)?;
        let order_ticket = PlaceTicket {
            side: ticket.side,
            user_id: ticket.user_id,
            target: ticket.target.clone(),
            leverage: Some(leverage),
            order_type: ticket.order_type,
            tif: ticket.tif,
            price: Some(ticket.price),
            volume: ticket.volume,
            volume_unit: VolumeUnit::Base,
            post_only: false,
            reduce_only: ticket.reduce_only,
            stop_price: None,
            display_volume: None,
            expiry_ms: None,
            maker_fee_rate: ticket.maker_fee_rate,
            taker_fee_rate: ticket.taker_fee_rate,
            client_order_id: ticket.client_order_id.clone(),
            wait_ms: None,
        };
        let mut order = order_ticket.build_order(symbol.symbol_id)?;
        let reference_price = ticket.price;
        if order.live == OrderType::Market {
            // A market-at-trigger conditional has no engine limit price; the
            // positive ticket price is the reference used only to size the
            // isolated-margin hold at placement.
            if reference_price <= Fixed::ZERO {
                return Err(ApiError::bad_request(
                    "market conditional requires a positive reference price",
                ));
            }
            order.price = Fixed::ZERO;
            order.tif = TimeInForce::Ioc;
        }
        validate_order_shape(&spec, &order)?;
        perp.guard_order(&spec, &order, ticket.reduce_only).await?;
        let intent = perp
            .place_conditional(
                ticket.user_id,
                ticket.client_order_id.as_deref(),
                &order,
                reference_price,
                trigger_kind,
                ticket.trigger_price,
                leverage,
                ticket.reduce_only,
            )
            .await?;
        self.invalidate_caches().await;
        Ok(PerpConditionalOutcome {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            product: self.product,
            order_id: intent.order_id.to_string(),
            state: intent.state.as_str().to_string(),
            status_url: format!(
                "/api/v1/perp/conditionals/{}?target={}",
                intent.order_id, self.id
            ),
            message: "the conditional is durable; the mark trigger worker submits it when crossed"
                .to_string(),
        })
    }

    /// Perp placement: reserve margin on the perp ledger, perform the engine
    /// write inline, then bind or reject the durable intent. The perp outbox
    /// remains the recovery path when a dispatcher is deployed later.
    async fn place_perp(&self, ticket: PlaceTicket) -> Result<PlaceOutcome, ApiError> {
        let order_wait = Duration::from_millis(
            ticket
                .wait_ms
                .unwrap_or(self.order_wait.as_millis() as u64)
                .min(MAX_ORDER_WAIT_MS),
        );
        let perp = self.perp.as_ref().expect("perp checked");
        let Some(spec) = perp.instrument().await? else {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "perp_instrument_missing",
                format!(
                    "perp instrument {} is not configured on the ledger",
                    perp.instrument_id()
                ),
            ));
        };
        if spec.target != perp.target() {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "perp_target_mismatch",
                format!(
                    "perp instrument {} targets {} but the BFF is configured for {}",
                    perp.instrument_id(),
                    spec.target,
                    perp.target()
                ),
            ));
        }
        let leverage = ticket.leverage.unwrap_or(1);
        if ticket.volume_unit != VolumeUnit::Base {
            return Err(ApiError::bad_request(
                "perp orders use base volume; set volume_unit=base",
            ));
        }
        if ticket.stop_price.is_some_and(|price| price > Fixed::ZERO) {
            return Err(ApiError::bad_request(
                "perp stop orders are not supported yet; use a reduce-only close",
            ));
        }
        if ticket
            .display_volume
            .is_some_and(|volume| volume > Fixed::ZERO)
        {
            return Err(ApiError::bad_request(
                "perp iceberg orders are not supported yet",
            ));
        }
        let symbol: SymbolConfig = self.symbol_config_cached().await?;
        validate_product(&symbol, Product::Perpetual, leverage)?;
        let order = ticket.build_order(symbol.symbol_id)?;
        validate_order_shape(&spec, &order)?;
        // Risk gate: the live mark is fetched before any ledger reservation or
        // engine write, so a stale index or out-of-band price never consumes a
        // sequence or writes a mark record.
        perp.guard_order(&spec, &order, ticket.reduce_only).await?;
        let fallback_price = if Self::needs_market_reference(&order) {
            self.market_reference_price(&order, &symbol).await?
        } else {
            None
        };
        let economics = estimate_ticket_economics(
            &order,
            &symbol,
            fallback_price,
            Product::Perpetual,
            leverage,
        )
        .ok_or_else(|| {
            ApiError::bad_request(
                "perp placement needs a reference price and sufficient ticket data",
            )
        })?;
        let intent = perp
            .place_intent(
                ticket.user_id,
                ticket.client_order_id.as_deref(),
                &order,
                &economics,
                leverage,
                ticket.reduce_only,
            )
            .await?;
        self.invalidate_caches().await;

        // Idempotent retry: the durable intent already exists. Never write the
        // engine twice for the same client key. When the intent is already
        // bound (or terminal), return the same accepted order and engine
        // sequence; only a still-unbound key is a pending retry.
        if intent.state != matchengine_perp_ledger::types::OrderState::PendingSubmit {
            if let Some(view) = perp.order(intent.order_id).await?
                && (view.order.engine_sequence.is_some() || view.order.state.is_terminal())
            {
                if !view.order.state.is_terminal() {
                    self.remember_leverage(view.order.engine_sequence, view.order.leverage);
                }
                return Ok(PlaceOutcome::Accepted(self.perp_result(&intent, &view)));
            }
            return Ok(PlaceOutcome::Pending(PendingOrder {
                schema_version: SCHEMA_VERSION,
                target: self.public_id(),
                product: self.product,
                intent_id: intent.order_id.to_string(),
                state: intent.state.as_str().to_string(),
                engine_sequence: None,
                status_url: format!("/api/v1/orders/{}?target={}", intent.order_id, self.id),
                message: "the perp intent is still pending bind; poll its status".to_string(),
                status: "PENDING_NEW".to_string(),
                client_order_id: ticket.client_order_id.clone(),
            }));
        }

        // Ledger-only entry: the standalone perp dispatcher is the sole
        // engine writer. The BFF observes the replicated bind/terminal state
        // and never races it with an inline write.
        if self.order_entry == OrderEntryMode::Ledger {
            if order_wait.is_zero() {
                return Ok(self.perp_pending_order(
                    &intent,
                    "pending_submit",
                    "the perp intent is durable; the dispatcher submits it asynchronously",
                ));
            }
            let view = perp.wait_for_submit(intent.order_id, order_wait).await?;
            if let Some(view) = view
                && (view.order.state.is_terminal() || view.order.engine_sequence.is_some())
            {
                if !view.order.state.is_terminal() {
                    self.remember_leverage(view.order.engine_sequence, view.order.leverage);
                }
                return Ok(PlaceOutcome::Accepted(self.perp_result(&intent, &view)));
            }
            return Ok(self.perp_pending_order(
                &intent,
                "pending_submit",
                "the perp dispatcher has not bound the intent yet",
            ));
        }

        let result = self
            .write(MatchEngineRequest::Place {
                order,
                client_order_id: Some(format!("perp-intent:{}", intent.order_id)),
            })
            .await;
        match result {
            Ok(mut result) => {
                result.intent_id = Some(intent.order_id.to_string());
                let rejected = result.sequence.is_some_and(|sequence| {
                    result.events.iter().any(|event| {
                        event.kind == MatchEventKind::Rejected && event.order_sequence == sequence
                    })
                });
                let terminal = result
                    .sequence
                    .and_then(|sequence| terminal_without_fill(&result.events, sequence));
                if result.error.is_some() || rejected || result.sequence.is_none() {
                    if let Err(error) = perp.reject(intent.order_id).await {
                        result.error = Some(error.message);
                    }
                    if rejected {
                        result.state = Some("rejected".to_string());
                    }
                } else if let Some(sequence) = result.sequence {
                    if let Err(error) = perp.bind(intent.order_id, sequence).await {
                        // The engine order exists; keep the intent pending for
                        // the future dispatcher/reconciliation path.
                        result.state = Some("bind_pending".to_string());
                        result.error = Some(error.message);
                    } else if let Some(kind) = terminal {
                        let _ = perp.cancel_order(intent.order_id).await;
                        result.state = Some(
                            match kind {
                                MatchEventKind::Cancelled => "cancelled",
                                MatchEventKind::Expired => "expired",
                                _ => "terminal",
                            }
                            .to_string(),
                        );
                        self.take_leverage(sequence);
                    } else {
                        self.remember_leverage(Some(sequence), leverage);
                    }
                }
                Ok(PlaceOutcome::Accepted(result))
            }
            Err(error) => {
                let _ = perp.reject(intent.order_id).await;
                Err(error)
            }
        }
    }

    fn perp_pending_order(
        &self,
        intent: &crate::perp_flow::PerpIntent,
        state: &str,
        message: impl Into<String>,
    ) -> PlaceOutcome {
        PlaceOutcome::Pending(PendingOrder {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            product: self.product,
            intent_id: intent.order_id.to_string(),
            state: state.to_string(),
            status: lifecycle_status(state, false, false),
            engine_sequence: None,
            status_url: format!("/api/v1/orders/{}?target={}", intent.order_id, self.id),
            message: message.into(),
            client_order_id: None,
        })
    }

    fn perp_result(
        &self,
        intent: &crate::perp_flow::PerpIntent,
        view: &matchengine_perp_ledger::types::OrderView,
    ) -> OrderResult {
        OrderResult {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            product: self.product,
            sequence: view.order.engine_sequence,
            log_index: 0,
            events: Vec::new(),
            events_truncated: false,
            error: None,
            intent_id: Some(intent.order_id.to_string()),
            state: Some(view.order.state.as_str().to_string()),
            status: lifecycle_status(
                view.order.state.as_str(),
                view.order.cancel_pending,
                view.order.pending_amend.is_some(),
            ),
            client_order_id: view.client_order_id.clone(),
            price: Some(view.order.price),
            orig_qty: Some(view.order.volume),
            executed_qty: Some(view.order.filled_volume),
        }
    }

    /// Order result projected from a fresh perp ledger view.
    fn perp_result_from_view(
        &self,
        view: &matchengine_perp_ledger::types::OrderView,
    ) -> OrderResult {
        OrderResult {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            product: self.product,
            sequence: view.order.engine_sequence,
            log_index: 0,
            events: Vec::new(),
            events_truncated: false,
            error: None,
            intent_id: Some(view.order.id.to_string()),
            state: Some(view.order.state.as_str().to_string()),
            status: lifecycle_status(
                view.order.state.as_str(),
                view.order.cancel_pending,
                view.order.pending_amend.is_some(),
            ),
            client_order_id: view.client_order_id.clone(),
            price: Some(view.order.price),
            orig_qty: Some(view.order.volume),
            executed_qty: Some(view.order.filled_volume),
        }
    }

    async fn place_delivery_conditional(
        &self,
        ticket: ConditionalTicket,
    ) -> Result<PerpConditionalOutcome, ApiError> {
        let delivery = self.delivery.as_ref().expect("delivery checked");
        let Some(spec) = delivery.contract().await? else {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "delivery_contract_missing",
                format!(
                    "delivery contract {} is not configured on the ledger",
                    delivery.contract_id()
                ),
            ));
        };
        if spec.target != delivery.target() {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "delivery_target_mismatch",
                format!(
                    "delivery contract {} targets {} but the BFF is configured for {}",
                    delivery.contract_id(),
                    spec.target,
                    delivery.target()
                ),
            ));
        }
        let leverage = ticket.leverage.unwrap_or(1);
        if leverage == 0 || leverage > spec.max_leverage {
            return Err(ApiError::bad_request(format!(
                "delivery leverage must be between 1 and {}",
                spec.max_leverage
            )));
        }
        let trigger_kind = parse_trigger_kind(&ticket.trigger_kind)?;
        let symbol: SymbolConfig = self.symbol_config_cached().await?;
        validate_product(&symbol, Product::Delivery, leverage)?;
        let order_ticket = PlaceTicket {
            side: ticket.side,
            user_id: ticket.user_id,
            target: ticket.target.clone(),
            leverage: Some(leverage),
            order_type: ticket.order_type,
            tif: ticket.tif,
            price: Some(ticket.price),
            volume: ticket.volume,
            volume_unit: VolumeUnit::Base,
            post_only: false,
            reduce_only: ticket.reduce_only,
            stop_price: None,
            display_volume: None,
            expiry_ms: None,
            maker_fee_rate: ticket.maker_fee_rate,
            taker_fee_rate: ticket.taker_fee_rate,
            client_order_id: ticket.client_order_id.clone(),
            wait_ms: None,
        };
        let mut order = order_ticket.build_order(symbol.symbol_id)?;
        let reference_price = ticket.price;
        if order.live == OrderType::Market {
            if reference_price <= Fixed::ZERO {
                return Err(ApiError::bad_request(
                    "market conditional requires a positive reference price",
                ));
            }
            order.price = Fixed::ZERO;
            order.tif = TimeInForce::Ioc;
        }
        validate_delivery_order_shape(&spec, &order)?;
        delivery
            .guard_order(&spec, &order, ticket.reduce_only)
            .await?;
        let intent = delivery
            .place_conditional(
                ticket.user_id,
                ticket.client_order_id.as_deref(),
                &order,
                reference_price,
                trigger_kind,
                ticket.trigger_price,
                leverage,
                ticket.reduce_only,
            )
            .await?;
        self.invalidate_caches().await;
        Ok(PerpConditionalOutcome {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            product: self.product,
            order_id: intent.order_id.to_string(),
            state: intent.state.as_str().to_string(),
            status_url: format!(
                "/api/v1/perp/conditionals/{}?target={}",
                intent.order_id, self.id
            ),
            message: "the conditional is durable; the mark trigger worker submits it when crossed"
                .to_string(),
        })
    }

    fn delivery_result_from_view(
        &self,
        view: &matchengine_perp_ledger::types::OrderView,
    ) -> OrderResult {
        OrderResult {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            product: self.product,
            sequence: view.order.engine_sequence,
            log_index: 0,
            events: Vec::new(),
            events_truncated: false,
            error: None,
            intent_id: Some(view.order.id.to_string()),
            state: Some(view.order.state.as_str().to_string()),
            status: lifecycle_status(
                view.order.state.as_str(),
                view.order.cancel_pending,
                view.order.pending_amend.is_some(),
            ),
            client_order_id: view.client_order_id.clone(),
            price: Some(view.order.price),
            orig_qty: Some(view.order.volume),
            executed_qty: Some(view.order.filled_volume),
        }
    }

    fn pending_delivery_order(
        &self,
        intent_id: u128,
        state: &str,
        message: impl Into<String>,
        client_order_id: Option<String>,
    ) -> PlaceOutcome {
        PlaceOutcome::Pending(PendingOrder {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            product: self.product,
            intent_id: intent_id.to_string(),
            state: state.to_string(),
            status: lifecycle_status(state, false, false),
            engine_sequence: None,
            status_url: format!("/api/v1/orders/{}?target={}", intent_id, self.id),
            message: message.into(),
            client_order_id,
        })
    }

    /// Inverse delivery placement: reserve base-coin isolated margin on the
    /// delivery ledger, perform the engine write inline when configured, then
    /// bind or reject the durable intent.
    async fn place_delivery(&self, ticket: PlaceTicket) -> Result<PlaceOutcome, ApiError> {
        let order_wait = Duration::from_millis(
            ticket
                .wait_ms
                .unwrap_or(self.order_wait.as_millis() as u64)
                .min(MAX_ORDER_WAIT_MS),
        );
        let delivery = self.delivery.as_ref().expect("delivery checked");
        let Some(spec) = delivery.contract().await? else {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "delivery_contract_missing",
                format!(
                    "delivery contract {} is not configured on the ledger",
                    delivery.contract_id()
                ),
            ));
        };
        if spec.target != delivery.target() {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "delivery_target_mismatch",
                format!(
                    "delivery contract {} targets {} but the BFF is configured for {}",
                    delivery.contract_id(),
                    spec.target,
                    delivery.target()
                ),
            ));
        }
        let leverage = ticket.leverage.unwrap_or(1);
        if leverage == 0 || leverage > spec.max_leverage {
            return Err(ApiError::bad_request(format!(
                "delivery leverage must be between 1 and {}",
                spec.max_leverage
            )));
        }
        if ticket.volume_unit != VolumeUnit::Base {
            return Err(ApiError::bad_request(
                "delivery orders use contract volume; set volume_unit=base",
            ));
        }
        if ticket.stop_price.is_some_and(|price| price > Fixed::ZERO) {
            return Err(ApiError::bad_request(
                "delivery stop orders are not supported yet; use a reduce-only close",
            ));
        }
        if ticket
            .display_volume
            .is_some_and(|volume| volume > Fixed::ZERO)
        {
            return Err(ApiError::bad_request(
                "delivery iceberg orders are not supported yet",
            ));
        }
        let symbol: SymbolConfig = self.symbol_config_cached().await?;
        validate_product(&symbol, Product::Delivery, leverage)?;
        let order = ticket.build_order(symbol.symbol_id)?;
        validate_delivery_order_shape(&spec, &order)?;
        delivery
            .guard_order(&spec, &order, ticket.reduce_only)
            .await?;
        let fallback_price = if Self::needs_market_reference(&order) {
            self.market_reference_price(&order, &symbol).await?
        } else {
            None
        };
        let economics = estimate_delivery_contract_ticket_economics(
            &order,
            &symbol,
            fallback_price,
            spec.contract_multiplier,
            leverage,
            ticket.reduce_only,
            spec.maker_fee_rate.max(spec.taker_fee_rate),
        )
        .ok_or_else(|| {
            ApiError::bad_request(
                "delivery placement needs a reference price and sufficient ticket data",
            )
        })?;
        let intent = delivery
            .place_intent(
                ticket.user_id,
                ticket.client_order_id.as_deref(),
                &order,
                &economics,
                leverage,
                ticket.reduce_only,
            )
            .await?;
        self.invalidate_caches().await;

        if intent.state != matchengine_delivery_ledger::types::OrderState::PendingSubmit {
            if let Some(view) = delivery.order(intent.order_id).await?
                && (view.order.engine_sequence.is_some() || view.order.state.is_terminal())
            {
                if !view.order.state.is_terminal() {
                    self.remember_leverage(view.order.engine_sequence, view.order.leverage);
                }
                return Ok(PlaceOutcome::Accepted(
                    self.delivery_result_from_view(&view),
                ));
            }
            return Ok(self.pending_delivery_order(
                intent.order_id,
                intent.state.as_str(),
                "the delivery intent is still pending bind; poll its status",
                ticket.client_order_id.clone(),
            ));
        }

        if self.order_entry == OrderEntryMode::Ledger {
            if order_wait.is_zero() {
                return Ok(self.pending_delivery_order(
                    intent.order_id,
                    "pending_submit",
                    "the delivery intent is durable; the dispatcher submits it asynchronously",
                    ticket.client_order_id.clone(),
                ));
            }
            let view = delivery
                .wait_for_submit(intent.order_id, order_wait)
                .await?;
            if let Some(view) = view
                && (view.order.state.is_terminal() || view.order.engine_sequence.is_some())
            {
                if !view.order.state.is_terminal() {
                    self.remember_leverage(view.order.engine_sequence, view.order.leverage);
                }
                return Ok(PlaceOutcome::Accepted(
                    self.delivery_result_from_view(&view),
                ));
            }
            return Ok(self.pending_delivery_order(
                intent.order_id,
                "pending_submit",
                "the delivery dispatcher has not bound the intent yet",
                ticket.client_order_id.clone(),
            ));
        }

        let result = self
            .write(MatchEngineRequest::Place {
                order,
                client_order_id: Some(format!("delivery-intent:{}", intent.order_id)),
            })
            .await;
        match result {
            Ok(mut result) => {
                result.intent_id = Some(intent.order_id.to_string());
                let rejected = result.sequence.is_some_and(|sequence| {
                    result.events.iter().any(|event| {
                        event.kind == MatchEventKind::Rejected && event.order_sequence == sequence
                    })
                });
                let terminal = result
                    .sequence
                    .and_then(|sequence| terminal_without_fill(&result.events, sequence));
                if result.error.is_some() || rejected || result.sequence.is_none() {
                    if let Err(error) = delivery.reject(intent.order_id).await {
                        result.error = Some(error.message);
                    }
                    if rejected {
                        result.state = Some("rejected".to_string());
                    }
                } else if let Some(sequence) = result.sequence {
                    if let Err(error) = delivery.bind(intent.order_id, sequence).await {
                        result.state = Some("bind_pending".to_string());
                        result.error = Some(error.message);
                    } else if let Some(kind) = terminal {
                        let _ = delivery.cancel_order(intent.order_id).await;
                        result.state = Some(
                            match kind {
                                MatchEventKind::Cancelled => "cancelled",
                                MatchEventKind::Expired => "expired",
                                _ => "terminal",
                            }
                            .to_string(),
                        );
                        self.take_leverage(sequence);
                    } else {
                        self.remember_leverage(Some(sequence), leverage);
                    }
                }
                Ok(PlaceOutcome::Accepted(result))
            }
            Err(error) => {
                let _ = delivery.reject(intent.order_id).await;
                Err(error)
            }
        }
    }

    async fn cancel_delivery(&self, request: CancelTicket) -> Result<OrderResult, ApiError> {
        let delivery = self.delivery.as_ref().expect("delivery checked");
        let view = delivery
            .order_by_sequence_for_user(request.sequence, request.user_id)
            .await?
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "order_not_found",
                    format!("no delivery order for sequence {}", request.sequence),
                )
            })?;
        if view.order.user != request.user_id {
            return Err(ApiError::conflict(
                "not_order_owner",
                format!(
                    "order {} belongs to user {}",
                    request.sequence, view.order.user
                ),
            ));
        }
        if view.order.state.is_terminal() {
            return Err(ApiError::conflict(
                "order_terminal",
                format!("order {} is already terminal", request.sequence),
            ));
        }
        let wait = Duration::from_millis(
            request
                .wait_ms
                .unwrap_or(self.order_wait.as_millis() as u64)
                .min(MAX_ORDER_WAIT_MS),
        );
        delivery.cancel_intent(view.order.id).await?;
        self.invalidate_caches().await;
        if self.order_entry == OrderEntryMode::Ledger {
            let settled = match delivery.wait_for_cancel(view.order.id, wait).await {
                Ok(view) => view,
                Err(error) => {
                    let mut result = self.ledger_pending_result(
                        view.order.id,
                        view.order.engine_sequence,
                        "pending_cancel",
                    );
                    result.error = Some(error.message);
                    return Ok(result);
                }
            };
            if settled.cancel == Some(matchengine_perp_ledger::types::OutboxState::Dead)
                && !settled.order.state.is_terminal()
                && !settled.order.cancel_pending
            {
                return Err(ApiError::conflict(
                    "cancel_rejected",
                    "the engine rejected the delivery cancel",
                ));
            }
            let mut result = self.delivery_result_from_view(&settled);
            if !settled.order.state.is_terminal()
                && (settled.order.cancel_pending
                    || settled.cancel == Some(matchengine_perp_ledger::types::OutboxState::Pending))
            {
                result.state = Some("pending_cancel".to_string());
                result.status = "PENDING_CANCEL".to_string();
            } else {
                self.take_leverage(request.sequence);
            }
            return Ok(result);
        }
        let side = match view.order.side {
            matchengine_perp_ledger::types::OrderSide::Buy => OrderSide::Buy,
            matchengine_perp_ledger::types::OrderSide::Sell => OrderSide::Sell,
        };
        let mut order = Order::new(side, view.order.price, Fixed::ZERO, request.sequence);
        order.symbol_id = self.symbol_id().await?;
        let result = self
            .write(MatchEngineRequest::Cancel {
                order,
                client_request_id: Some(engine_cancel_key(&order, view.order.id)),
            })
            .await?;
        if result.error.is_none() {
            delivery.cancel_order(view.order.id).await?;
            self.take_leverage(request.sequence);
        }
        Ok(result)
    }

    async fn amend_delivery(&self, request: AmendTicket) -> Result<OrderResult, ApiError> {
        let delivery = self.delivery.as_ref().expect("delivery checked");
        let view = delivery
            .order_by_sequence_for_user(request.sequence, request.user_id)
            .await?
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "order_not_found",
                    format!("no delivery order for sequence {}", request.sequence),
                )
            })?;
        if view.order.user != request.user_id {
            return Err(ApiError::conflict(
                "not_order_owner",
                format!(
                    "order {} belongs to user {}",
                    request.sequence, view.order.user
                ),
            ));
        }
        if view.order.state.is_terminal() {
            return Err(ApiError::conflict(
                "order_terminal",
                format!("order {} is already terminal", request.sequence),
            ));
        }
        if view.order.cancel_pending || view.order.pending_amend.is_some() {
            return Err(ApiError::conflict(
                "amend_pending",
                format!("order {} has a pending cancel or amend", request.sequence),
            ));
        }
        let new_price = request.new_price.unwrap_or(view.order.price);
        let new_open = request
            .new_volume
            .unwrap_or_else(|| view.order.open_volume());
        if new_price <= Fixed::ZERO || new_open <= Fixed::ZERO {
            return Err(ApiError::bad_request(
                "delivery amend needs a positive price and open volume",
            ));
        }
        let Some(spec) = delivery.contract().await? else {
            return Err(ApiError::bad_request("delivery contract is not configured"));
        };
        let mut probe = view.order.engine_order;
        probe.price = new_price;
        probe.volume = new_open;
        validate_delivery_order_shape(&spec, &probe)?;
        let old_notional = matchengine_delivery_ledger::math::notional_base(
            view.order.open_volume(),
            spec.contract_multiplier,
            view.order.price,
        )
        .unwrap_or(Fixed::ZERO);
        let new_notional = matchengine_delivery_ledger::math::notional_base(
            new_open,
            spec.contract_multiplier,
            new_price,
        )
        .unwrap_or(Fixed::ZERO);
        if new_open > view.order.open_volume() || new_notional > old_notional {
            delivery
                .guard_order(&spec, &probe, view.order.reduce_only)
                .await?;
        }
        let new_hold = delivery
            .amended_hold(view.order.id, new_price, new_open)
            .await?;
        delivery
            .amend_intent(view.order.id, new_price, new_open, new_hold)
            .await?;
        self.invalidate_caches().await;
        if self.order_entry != OrderEntryMode::Ledger {
            let side = match view.order.side {
                matchengine_perp_ledger::types::OrderSide::Buy => OrderSide::Buy,
                matchengine_perp_ledger::types::OrderSide::Sell => OrderSide::Sell,
            };
            let mut order = Order::new(side, view.order.price, Fixed::ZERO, request.sequence);
            order.symbol_id = self.symbol_id().await?;
            let request_id = engine_amend_key(
                &order,
                view.order.id,
                view.order.open_volume(),
                Some(new_price),
                Some(new_open),
            );
            let result = self
                .write(MatchEngineRequest::Amend {
                    order,
                    price: Some(new_price),
                    volume: Some(new_open),
                    client_request_id: Some(request_id),
                })
                .await;
            match result {
                Ok(mut result) => {
                    result.intent_id = Some(view.order.id.to_string());
                    let rejected = result.error.is_some()
                        || result
                            .events
                            .iter()
                            .any(|event| event.kind == MatchEventKind::Rejected);
                    if rejected {
                        let _ = delivery.reject_amend(view.order.id).await;
                        result.state = Some("rejected".to_string());
                        result.status = "REJECTED".to_string();
                        return Ok(result);
                    }
                    if let Err(error) = delivery.confirm_amend(view.order.id).await {
                        result.error = Some(error.message);
                        return Ok(result);
                    }
                    let amended = amended_sequence(&result, request.sequence);
                    if let Some(sequence) = amended
                        && sequence != request.sequence
                        && let Err(error) = delivery.bind(view.order.id, sequence).await
                    {
                        result.error = Some(error.message);
                    }
                    self.take_leverage(request.sequence);
                    self.remember_leverage(
                        Some(amended.unwrap_or(request.sequence)),
                        view.order.leverage,
                    );
                    result.state = Some("open".to_string());
                    result.status = "NEW".to_string();
                    Ok(result)
                }
                Err(error) => {
                    if is_definite_rejection(&error) {
                        let _ = delivery.reject_amend(view.order.id).await;
                    }
                    Err(error)
                }
            }
        } else {
            let wait = Duration::from_millis(
                request
                    .wait_ms
                    .unwrap_or(self.order_wait.as_millis() as u64)
                    .min(MAX_ORDER_WAIT_MS),
            );
            let settled = match delivery.wait_for_amend(view.order.id, wait).await {
                Ok(view) => view,
                Err(error) => {
                    let mut result = self.ledger_pending_result(
                        view.order.id,
                        view.order.engine_sequence,
                        "pending_amend",
                    );
                    result.error = Some(error.message);
                    return Ok(result);
                }
            };
            if settled.amend == Some(matchengine_perp_ledger::types::OutboxState::Dead)
                && !settled.order.state.is_terminal()
                && settled.order.pending_amend.is_none()
            {
                let mut result = self.delivery_result_from_view(&settled);
                result.error = Some("amend_rejected".to_string());
                return Ok(result);
            }
            let mut result = self.delivery_result_from_view(&settled);
            if settled.order.pending_amend.is_some() && !settled.order.state.is_terminal() {
                result.state = Some("pending_amend".to_string());
                result.status = "PENDING_AMEND".to_string();
            }
            Ok(result)
        }
    }

    async fn place_ledger(&self, ticket: PlaceTicket) -> Result<PlaceOutcome, ApiError> {
        let order_wait = Duration::from_millis(
            ticket
                .wait_ms
                .unwrap_or(self.order_wait.as_millis() as u64)
                .min(MAX_ORDER_WAIT_MS),
        );
        let product = self.product;
        let leverage = ticket.leverage.unwrap_or(1);
        let symbol: SymbolConfig = self.symbol_config_cached().await?;
        validate_product(&symbol, product, leverage)?;
        let order = ticket.build_order(symbol.symbol_id)?;
        let fallback_price = if Self::needs_market_reference(&order) {
            self.market_reference_price(&order, &symbol).await?
        } else {
            None
        };
        let economics =
            estimate_ticket_economics(&order, &symbol, fallback_price, product, leverage)
                .ok_or_else(|| {
                    ApiError::bad_request(
                        "ledger enforcement needs a reference price and sufficient ticket data",
                    )
                })?;
        let ledger = self.ledger.as_ref().expect("ledger checked");
        let intent = ledger
            .place_intent(
                ticket.user_id,
                ticket.client_order_id.as_deref(),
                &order,
                &symbol,
                &economics,
                product,
            )
            .await?;
        self.invalidate_caches().await;

        // `PlaceIntent` is idempotent by client key. If this key already
        // produced an intent, never write to the engine again: the order may
        // already be open, filled or terminal, and the engine dedupe window is
        // not a durable correctness barrier. Return the stored ledger state.
        if intent.state != OrderState::PendingSubmit {
            let view = ledger.order(intent.order_id).await?;
            let Some(view) = view else {
                return Err(ApiError::new(
                    StatusCode::NOT_FOUND,
                    "intent_not_found",
                    format!("ledger intent {} disappeared", intent.order_id),
                ));
            };
            if view.order.state == OrderState::Unknown || view.submit == OutboxState::Quarantined {
                return Ok(self.pending_order(
                    &intent,
                    view.order.engine_sequence,
                    view.order.state.as_str(),
                    "the intent is quarantined for operator reconciliation",
                ));
            }
            return Ok(PlaceOutcome::Accepted(self.ledger_result(&intent, &view)));
        }

        // Ledger-only entry: the dispatcher is the sole engine writer. The BFF
        // observes the replicated bind/reject through `GetOrder`; a timeout is
        // a `202`, never a second engine write.
        if self.order_entry == OrderEntryMode::Ledger {
            if order_wait.is_zero() {
                // Placement is the durable reservation. The dispatcher's engine
                // write and the ingestor's settlement are execution, so the
                // ticket returns without waiting for either.
                return Ok(self.pending_order(
                    &intent,
                    None,
                    "pending_submit",
                    "the intent is durable; the dispatcher submits it asynchronously",
                ));
            }
            let view = match ledger.wait_for_submit(intent.order_id, order_wait).await {
                Ok(view) => view,
                Err(error) => {
                    // The intent and hold are committed; a read failure must
                    // not invite a retry with a new key. Return the status URL.
                    return Ok(self.pending_order(&intent, None, "pending_submit", error.message));
                }
            };
            let pending = view.submit == OutboxState::Pending
                || view.order.state == OrderState::PendingSubmit;
            if pending {
                return Ok(self.pending_order(
                    &intent,
                    view.order.engine_sequence,
                    "pending_submit",
                    "the dispatcher has not bound the intent yet",
                ));
            }
            if view.order.state == OrderState::Unknown || view.submit == OutboxState::Quarantined {
                return Ok(self.pending_order(
                    &intent,
                    view.order.engine_sequence,
                    view.order.state.as_str(),
                    "the intent is quarantined for operator reconciliation",
                ));
            }
            if matches!(
                view.order.state,
                OrderState::Open | OrderState::PartiallyFilled
            ) {
                self.remember_leverage(view.order.engine_sequence, leverage);
            }
            return Ok(PlaceOutcome::Accepted(self.ledger_result(&intent, &view)));
        }

        let result = self
            .write(MatchEngineRequest::Place {
                order,
                client_order_id: Some(format!("intent:{}", intent.order_id)),
            })
            .await;
        match result {
            Ok(mut result) => {
                result.intent_id = Some(intent.order_id.to_string());
                let rejected = result.sequence.is_some_and(|sequence| {
                    result.events.iter().any(|event| {
                        event.kind == MatchEventKind::Rejected && event.order_sequence == sequence
                    })
                });
                if result.error.is_some() || rejected {
                    // A rejected placement never rests: release the hold and
                    // do not bind the sequence. The ingestor would otherwise
                    // see a rejection for a bound (open) order.
                    let _ = ledger.reject(intent.order_id).await;
                    result.state = Some(OrderState::Rejected.as_str().to_string());
                    return Ok(PlaceOutcome::Accepted(result));
                }
                let Some(sequence) = result.sequence else {
                    return Ok(self.pending_order(
                        &intent,
                        None,
                        "pending_submit",
                        "engine accepted the place without a sequence",
                    ));
                };
                // A no-fill market/IOC order is cancelled inside the same
                // engine entry. The ingestor may see that terminal event before
                // this bind and deliberately ignores terminal events for an
                // unbound sequence. Bind and finish in one command so the
                // sequence is retained for audit and the hold is released. A
                // terminal event with a fill must still take the normal bind
                // path so the ingestor can settle the fill.
                if let Some(kind) = terminal_without_fill(&result.events, sequence) {
                    let state = match kind {
                        MatchEventKind::Cancelled => OrderState::Cancelled,
                        MatchEventKind::Expired => OrderState::Expired,
                        _ => unreachable!("terminal_without_fill returns only terminal kinds"),
                    };
                    if let Err(error) = ledger
                        .bind_and_finish(intent.order_id, sequence, state)
                        .await
                    {
                        return Ok(self.pending_order(
                            &intent,
                            Some(sequence),
                            "pending_submit",
                            error.message,
                        ));
                    }
                    result.state = Some(state.as_str().to_string());
                    self.remember_leverage(Some(sequence), leverage);
                    return Ok(PlaceOutcome::Accepted(result));
                }
                if let Err(error) = ledger.bind(intent.order_id, sequence).await {
                    return Ok(self.pending_order(
                        &intent,
                        Some(sequence),
                        "pending_submit",
                        error.message,
                    ));
                }
                result.state = Some(OrderState::Open.as_str().to_string());
                self.remember_leverage(Some(sequence), leverage);
                Ok(PlaceOutcome::Accepted(result))
            }
            Err(error) => {
                if is_definite_rejection(&error) {
                    let _ = ledger.reject(intent.order_id).await;
                    Err(error)
                } else {
                    // The intent is durable. Returning a plain failure here
                    // would invite a retry with a new key and a second hold;
                    // return 202 and let the client poll the intent instead.
                    Ok(self.pending_order(&intent, None, "pending_submit", error.message))
                }
            }
        }
    }

    /// Builds the BFF response for a ledger-owned outcome. The ledger stores
    /// the authoritative state and engine sequence; it does not replay engine
    /// events to the BFF, so `events` is empty and the desk reads the book /
    /// event feed as usual.
    fn ledger_result(&self, intent: &LedgerIntent, view: &OrderView) -> OrderResult {
        OrderResult {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            product: self.product,
            sequence: view.order.engine_sequence,
            log_index: 0,
            events: Vec::new(),
            events_truncated: false,
            error: None,
            intent_id: Some(intent.order_id.to_string()),
            state: Some(view.order.state.as_str().to_string()),
            status: lifecycle_status(
                view.order.state.as_str(),
                view.order.cancel_pending,
                view.order.pending_amend.is_some(),
            ),
            client_order_id: view.client_order_id.clone(),
            price: Some(view.order.price),
            orig_qty: Some(view.order.volume),
            executed_qty: Some(view.order.filled_volume),
        }
    }

    /// The BFF could not read the durable intent after reserving it. The hold
    /// and intent still exist; report an unknown outcome so the client polls
    /// instead of retrying with a new key.
    fn ledger_error_result(
        &self,
        intent: &LedgerIntent,
        message: impl Into<String>,
    ) -> OrderResult {
        OrderResult {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            product: self.product,
            sequence: None,
            log_index: 0,
            events: Vec::new(),
            events_truncated: false,
            error: Some(message.into()),
            intent_id: Some(intent.order_id.to_string()),
            state: Some("unknown".to_string()),
            status: "PENDING_NEW".to_string(),
            client_order_id: None,
            price: None,
            orig_qty: None,
            executed_qty: None,
        }
    }

    /// A cancel/amend whose durable intent exists but whose dispatcher
    /// observation failed or timed out. The caller polls the status route.
    fn ledger_pending_result(
        &self,
        intent_id: u128,
        sequence: Option<u64>,
        state: &str,
    ) -> OrderResult {
        OrderResult {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            product: self.product,
            sequence,
            log_index: 0,
            events: Vec::new(),
            events_truncated: false,
            error: None,
            intent_id: Some(intent_id.to_string()),
            state: Some(state.to_string()),
            status: lifecycle_status(state, false, false),
            client_order_id: None,
            price: None,
            orig_qty: None,
            executed_qty: None,
        }
    }

    /// A reference price is only needed when the ticket has no price of its
    /// own to size the hold: a plain market order. Priced limits, stop-limits
    /// and stop-markets derive their notional from the order price or trigger.
    fn needs_market_reference(order: &Order) -> bool {
        order.live == OrderType::Market
            && order.price <= Fixed::ZERO
            && order.stop_price <= Fixed::ZERO
    }

    /// Reference price used to size a ledger hold. A base-volume market order
    /// reserves the worst visible level it can sweep plus a protection buffer;
    /// the last trade alone can be far below the next fill. Limit/stop tickets
    /// keep their own price, and the last trade remains the fallback when the
    /// book side is empty.
    async fn market_reference_price(
        &self,
        order: &Order,
        symbol: &SymbolConfig,
    ) -> Result<Option<Fixed>, ApiError> {
        if order.live != OrderType::Market
            || order.price > Fixed::ZERO
            || order.stop_price > Fixed::ZERO
        {
            return self.read_optional_fixed("orderbook_last_trade_price").await;
        }
        let depth: BookDepth = self.read_json("orderbook_depth:200").await?;
        let last_trade = self
            .read_optional_fixed("orderbook_last_trade_price")
            .await?;
        let levels = match order.side {
            OrderSide::Buy => &depth.asks,
            OrderSide::Sell => &depth.bids,
        };
        Ok(market_protection_price(
            order.side,
            order.open_volume(),
            levels,
            last_trade,
            symbol.price_tick,
        ))
    }

    fn pending_order(
        &self,
        intent: &LedgerIntent,
        engine_sequence: Option<u64>,
        state: &str,
        message: impl Into<String>,
    ) -> PlaceOutcome {
        PlaceOutcome::Pending(PendingOrder {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            product: self.product,
            intent_id: intent.order_id.to_string(),
            // A bound sequence can still be pending in the ledger when the
            // dispatcher has not committed the bind yet; the caller passes the
            // current durable state.
            state: state.to_string(),
            status: lifecycle_status(state, false, false),
            engine_sequence,
            status_url: format!("/api/v1/orders/{}?target={}", intent.order_id, self.id),
            message: message.into(),
            client_order_id: None,
        })
    }

    pub async fn order_status(&self, intent_id: u128) -> Result<OrderStatusResponse, ApiError> {
        if let Some(perp) = &self.perp {
            let view = perp.order(intent_id).await?.ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "order_not_found",
                    format!("no perp intent for {intent_id}"),
                )
            })?;
            return Ok(OrderStatusResponse {
                schema_version: SCHEMA_VERSION,
                target: self.public_id(),
                product: self.product,
                intent_id: view.order.id.to_string(),
                state: view.order.state.as_str().to_string(),
                status: lifecycle_status(
                    view.order.state.as_str(),
                    view.order.cancel_pending,
                    view.order.pending_amend.is_some(),
                ),
                engine_sequence: view.order.engine_sequence,
                cancel_pending: view.order.cancel_pending,
                amend_pending: view.order.pending_amend.is_some(),
                submit: view.submit.as_str().to_string(),
                cancel: view.cancel.map(|state| state.as_str().to_string()),
                amend: view.amend.map(|state| state.as_str().to_string()),
                client_order_id: view.client_order_id.clone(),
            });
        }
        if let Some(delivery) = &self.delivery {
            let view = delivery.order(intent_id).await?.ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "order_not_found",
                    format!("no delivery intent for {intent_id}"),
                )
            })?;
            return Ok(OrderStatusResponse {
                schema_version: SCHEMA_VERSION,
                target: self.public_id(),
                product: self.product,
                intent_id: view.order.id.to_string(),
                state: view.order.state.as_str().to_string(),
                status: lifecycle_status(
                    view.order.state.as_str(),
                    view.order.cancel_pending,
                    view.order.pending_amend.is_some(),
                ),
                engine_sequence: view.order.engine_sequence,
                cancel_pending: view.order.cancel_pending,
                amend_pending: view.order.pending_amend.is_some(),
                submit: view.submit.as_str().to_string(),
                cancel: view.cancel.map(|state| state.as_str().to_string()),
                amend: view.amend.map(|state| state.as_str().to_string()),
                client_order_id: view.client_order_id.clone(),
            });
        }
        let ledger = self.ledger.as_ref().ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "ledger_not_enabled",
                "ledger enforcement is not enabled for this target",
            )
        })?;
        let view = ledger.order(intent_id).await?.ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "order_not_found",
                format!("no ledger intent for {intent_id}"),
            )
        })?;
        Ok(OrderStatusResponse {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            product: self.product,
            intent_id: view.order.id.to_string(),
            state: view.order.state.as_str().to_string(),
            status: lifecycle_status(
                view.order.state.as_str(),
                view.order.cancel_pending,
                view.order.pending_amend.is_some(),
            ),
            engine_sequence: view.order.engine_sequence,
            cancel_pending: view.order.cancel_pending,
            amend_pending: view.order.pending_amend.is_some(),
            submit: view.submit.as_str().to_string(),
            cancel: view.cancel.map(|state| state.as_str().to_string()),
            amend: view.amend.map(|state| state.as_str().to_string()),
            client_order_id: view.client_order_id.clone(),
        })
    }

    /// Previews the order-system freeze and settlement legs for an order
    /// ticket without submitting it. Nothing here is engine state: the demo
    /// derives the estimate from the replicated symbol configuration, the
    /// order fields and the entered fee rates.
    pub async fn preview_freeze(&self, ticket: PlaceTicket) -> Result<FreezePreview, ApiError> {
        self.ensure_market_open()?;
        let product = self.product;
        let leverage = ticket.leverage.unwrap_or(1);
        if product == Product::Perpetual {
            validate_leverage(leverage).map_err(ApiError::bad_request)?;
        }
        let symbol: SymbolConfig = self.symbol_config_cached().await?;
        let order = ticket.build_order(symbol.symbol_id)?;
        let fallback_price = if Self::needs_market_reference(&order) {
            self.market_reference_price(&order, &symbol).await?
        } else {
            None
        };
        if product == Product::Delivery {
            let contract = match self.delivery.as_ref() {
                Some(delivery) => {
                    tokio::time::timeout(Duration::from_millis(750), delivery.contract())
                        .await
                        .ok()
                        .and_then(|result| result.ok())
                        .flatten()
                }
                None => None,
            };
            let multiplier = contract
                .as_ref()
                .map(|spec| spec.contract_multiplier)
                .or(self.delivery_multiplier_fixed)
                .unwrap_or(Fixed::from_units(1));
            let leverage_ok = leverage > 0
                && contract
                    .as_ref()
                    .is_none_or(|spec| leverage <= spec.max_leverage);
            let economics = leverage_ok
                .then(|| match contract.as_ref() {
                    Some(spec) => estimate_delivery_contract_ticket_economics(
                        &order,
                        &symbol,
                        fallback_price,
                        multiplier,
                        leverage,
                        ticket.reduce_only,
                        spec.maker_fee_rate.max(spec.taker_fee_rate),
                    ),
                    None => estimate_delivery_ticket_economics(
                        &order,
                        &symbol,
                        fallback_price,
                        multiplier,
                        leverage,
                        ticket.reduce_only,
                    ),
                })
                .flatten();
            let reason = economics.is_none().then(|| {
                if !leverage_ok {
                    "leverage must be positive and within the contract maximum".to_string()
                } else {
                    match order.live {
                        OrderType::Market => {
                            "no reference price: enter a stop price, place a resting opposite \
                             order, or trade first"
                                .to_string()
                        }
                        _ => "no reference price: enter a limit price".to_string(),
                    }
                }
            });
            return Ok(FreezePreview {
                schema_version: SCHEMA_VERSION,
                target: self.public_id(),
                product,
                economics,
                reason,
            });
        }
        let economics =
            estimate_ticket_economics(&order, &symbol, fallback_price, product, leverage);
        let reason = economics.is_none().then(|| {
            if product == Product::Perpetual && !perpetual_supported(&symbol) {
                PERPETUAL_POLICY_HINT.to_string()
            } else {
                match order.live {
                    OrderType::Market => {
                        "no reference price: enter a stop price, place a resting opposite \
                         order, or trade first"
                            .to_string()
                    }
                    _ => "no reference price: enter a limit price".to_string(),
                }
            }
        });
        Ok(FreezePreview {
            schema_version: SCHEMA_VERSION,
            target: self.public_id(),
            product,
            economics,
            reason,
        })
    }

    async fn ensure_order_owner(&self, sequence: u64, user_id: u64) -> Result<(), ApiError> {
        let order: Option<Order> = self
            .read_json(&format!("orderbook_order:{sequence}"))
            .await?;
        if let Some(order) = order
            && order.owner_id != Some(user_id)
        {
            return Err(ApiError::conflict(
                "not_order_owner",
                format!(
                    "order {sequence} belongs to user {}",
                    order.owner_id.unwrap_or(0)
                ),
            ));
        }
        Ok(())
    }

    pub async fn cancel(&self, request: CancelTicket) -> Result<OrderResult, ApiError> {
        self.reject_options_mutation()?;
        if self.perp.is_some() {
            return self.cancel_perp(request).await;
        }
        if self.delivery.is_some() {
            return self.cancel_delivery(request).await;
        }
        let sequence = request.sequence;
        let ledger_only = self.order_entry == OrderEntryMode::Ledger && self.ledger.is_some();
        if !ledger_only {
            self.ensure_order_owner(sequence, request.user_id).await?;
        }
        if ledger_only {
            // A resting engine order whose ledger intent was pruned or never
            // existed has no ledger binding to cancel through. Verify ownership
            // from the engine and cancel it directly by sequence so stale book
            // rows have a supported cleanup path.
            if let Some(ledger) = &self.ledger
                && let Err(error) = ledger
                    .order_by_sequence_for_user(sequence, request.user_id)
                    .await
                && error.status == StatusCode::NOT_FOUND
                && error.kind == "order_not_found"
            {
                return self
                    .cancel_unbound_engine_order(sequence, request.user_id)
                    .await;
            }
        }
        let mut order = Order::new(request.side, request.price, Fixed::ZERO, sequence);
        if !ledger_only {
            order.symbol_id = self.symbol_id().await?;
        }
        let mut ledger_intent = None;
        if let Some(ledger) = &self.ledger {
            let intent = if ledger_only {
                let intent = ledger
                    .order_by_sequence_for_user(sequence, request.user_id)
                    .await?;
                if intent.user != request.user_id {
                    return Err(ApiError::conflict(
                        "not_order_owner",
                        format!("order {sequence} belongs to user {}", intent.user),
                    ));
                }
                intent
            } else {
                ledger.order_by_sequence(sequence).await?
            };
            // The ledger holds the authoritative current terms. A stale price
            // from an old UI row must not select a different engine key or
            // turn a valid cancel into `order_not_found`.
            order.side = engine_order_side(intent.side);
            order.price = intent.price;
            if self.order_entry == OrderEntryMode::Ledger {
                let wait = Duration::from_millis(
                    request
                        .wait_ms
                        .unwrap_or(self.order_wait.as_millis() as u64)
                        .min(MAX_ORDER_WAIT_MS),
                );
                ledger.cancel_intent(intent.id).await?;
                self.invalidate_caches().await;
                let view = match ledger.wait_for_cancel(intent.id, wait).await {
                    Ok(view) => view,
                    Err(error) => {
                        let mut result = self.ledger_pending_result(
                            intent.id,
                            intent.engine_sequence,
                            "pending_cancel",
                        );
                        result.error = Some(error.message);
                        return Ok(result);
                    }
                };
                if matches!(
                    view.cancel,
                    Some(OutboxState::Dead | OutboxState::Quarantined)
                ) && !view.order.state.is_terminal()
                {
                    return Err(ApiError::conflict(
                        "cancel_rejected",
                        "the engine rejected the cancel or the dispatcher could not submit it; reconcile the intent",
                    ));
                }
                let intent_view = LedgerIntent {
                    order_id: intent.id,
                    state: view.order.state,
                };
                let mut result = self.ledger_result(&intent_view, &view);
                if !view.order.state.is_terminal()
                    && (view.order.cancel_pending || view.cancel == Some(OutboxState::Pending))
                {
                    result.state = Some("pending_cancel".to_string());
                    result.status = "PENDING_CANCEL".to_string();
                } else {
                    self.take_leverage(sequence);
                }
                return Ok(result);
            }
            ledger.cancel_intent(intent.id).await?;
            self.invalidate_caches().await;
            ledger_intent = Some(intent.id);
        }
        let client_request_id = match ledger_intent {
            Some(intent_id) => engine_cancel_key(&order, intent_id),
            None => cancel_request_id(&order, None),
        };
        let result = self
            .write(MatchEngineRequest::Cancel {
                order,
                client_request_id: Some(client_request_id),
            })
            .await?;
        if result.error.is_none() {
            self.take_leverage(sequence);
        }
        // The ingestor, not the BFF, applies the terminal event and releases
        // the hold, so fills that precede the cancel keep their engine order.
        // The inline path and the recovery dispatcher share one engine dedupe
        // key, so a duplicate attempt cannot produce a second cancel.
        Ok(result)
    }

    /// Perp cancel: record the cancel intent, perform the engine cancel inline,
    /// then finish the perp intent. The engine event ingestor remains the
    /// authoritative fill/terminal path.
    async fn cancel_perp(&self, request: CancelTicket) -> Result<OrderResult, ApiError> {
        let perp = self.perp.as_ref().expect("perp checked");
        let view = perp
            .order_by_sequence_for_user(request.sequence, request.user_id)
            .await?
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "order_not_found",
                    format!("no perp order for sequence {}", request.sequence),
                )
            })?;
        if view.order.user != request.user_id {
            return Err(ApiError::conflict(
                "not_order_owner",
                format!(
                    "order {} belongs to user {}",
                    request.sequence, view.order.user
                ),
            ));
        }
        if view.order.state.is_terminal() {
            return Err(ApiError::conflict(
                "order_terminal",
                format!("order {} is already terminal", request.sequence),
            ));
        }
        let wait = Duration::from_millis(
            request
                .wait_ms
                .unwrap_or(self.order_wait.as_millis() as u64)
                .min(MAX_ORDER_WAIT_MS),
        );
        perp.cancel_intent(view.order.id).await?;
        self.invalidate_caches().await;
        if self.order_entry == OrderEntryMode::Ledger {
            let settled = match perp.wait_for_cancel(view.order.id, wait).await {
                Ok(view) => view,
                Err(error) => {
                    let mut result = self.ledger_pending_result(
                        view.order.id,
                        view.order.engine_sequence,
                        "pending_cancel",
                    );
                    result.error = Some(error.message);
                    return Ok(result);
                }
            };
            if settled.cancel == Some(matchengine_perp_ledger::types::OutboxState::Dead)
                && !settled.order.state.is_terminal()
                && !settled.order.cancel_pending
            {
                return Err(ApiError::conflict(
                    "cancel_rejected",
                    "the engine rejected the perp cancel",
                ));
            }
            let mut result = self.perp_result_from_view(&settled);
            if !settled.order.state.is_terminal()
                && (settled.order.cancel_pending
                    || settled.cancel == Some(matchengine_perp_ledger::types::OutboxState::Pending))
            {
                result.state = Some("pending_cancel".to_string());
                result.status = "PENDING_CANCEL".to_string();
            } else {
                self.take_leverage(request.sequence);
            }
            return Ok(result);
        }
        let mut order = Order::new(
            match view.order.side {
                matchengine_perp_ledger::types::OrderSide::Buy => OrderSide::Buy,
                matchengine_perp_ledger::types::OrderSide::Sell => OrderSide::Sell,
            },
            view.order.price,
            Fixed::ZERO,
            request.sequence,
        );
        order.symbol_id = self.symbol_id().await?;
        let result = self
            .write(MatchEngineRequest::Cancel {
                order,
                client_request_id: Some(engine_cancel_key(&order, view.order.id)),
            })
            .await?;
        if result.error.is_none() {
            perp.cancel_order(view.order.id).await?;
            self.take_leverage(request.sequence);
        }
        Ok(result)
    }

    async fn amend_perp(&self, request: AmendTicket) -> Result<OrderResult, ApiError> {
        let perp = self.perp.as_ref().expect("perp checked");
        let view = perp
            .order_by_sequence_for_user(request.sequence, request.user_id)
            .await?
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "order_not_found",
                    format!("no perp order for sequence {}", request.sequence),
                )
            })?;
        if view.order.user != request.user_id {
            return Err(ApiError::conflict(
                "not_order_owner",
                format!(
                    "order {} belongs to user {}",
                    request.sequence, view.order.user
                ),
            ));
        }
        if view.order.state.is_terminal() {
            return Err(ApiError::conflict(
                "order_terminal",
                format!("order {} is already terminal", request.sequence),
            ));
        }
        if view.order.cancel_pending || view.order.pending_amend.is_some() {
            return Err(ApiError::conflict(
                "amend_pending",
                format!("order {} has a pending cancel or amend", request.sequence),
            ));
        }
        if self.order_entry != OrderEntryMode::Ledger {
            return Err(ApiError::bad_request(
                "perp amend requires ledger order entry",
            ));
        }
        let new_price = request.new_price.unwrap_or(view.order.price);
        let new_open = request
            .new_volume
            .unwrap_or_else(|| view.order.open_volume());
        if new_price <= Fixed::ZERO || new_open <= Fixed::ZERO {
            return Err(ApiError::bad_request(
                "perp amend needs a positive price and open volume",
            ));
        }
        let Some(spec) = perp.instrument().await? else {
            return Err(ApiError::bad_request("perp instrument is not configured"));
        };
        let mut probe = view.order.engine_order;
        probe.price = new_price;
        probe.volume = new_open;
        validate_order_shape(&spec, &probe)?;
        // Only a notional increase is new risk; a reduction stays possible
        // while the mark is stale or the market is halted.
        let current_notional = view.order.price * view.order.open_volume();
        let new_notional = new_price * new_open;
        if new_notional > current_notional {
            perp.guard_order(&spec, &probe, view.order.reduce_only)
                .await?;
        }
        let new_hold = perp.amended_hold(&view.order, new_price, new_open).await?;
        perp.amend_intent(view.order.id, new_price, new_open, new_hold)
            .await?;
        self.invalidate_caches().await;
        let wait = Duration::from_millis(
            request
                .wait_ms
                .unwrap_or(self.order_wait.as_millis() as u64)
                .min(MAX_ORDER_WAIT_MS),
        );
        let settled = match perp.wait_for_amend(view.order.id, wait).await {
            Ok(view) => view,
            Err(error) => {
                let mut result = self.ledger_pending_result(
                    view.order.id,
                    view.order.engine_sequence,
                    "pending_amend",
                );
                result.error = Some(error.message);
                return Ok(result);
            }
        };
        if settled.amend == Some(matchengine_perp_ledger::types::OutboxState::Dead)
            && !settled.order.state.is_terminal()
            && settled.order.pending_amend.is_none()
        {
            let mut result = self.perp_result_from_view(&settled);
            result.error = Some("amend_rejected".to_string());
            return Ok(result);
        }
        let mut result = self.perp_result_from_view(&settled);
        if settled.order.pending_amend.is_some() && !settled.order.state.is_terminal() {
            result.state = Some("pending_amend".to_string());
            result.status = "PENDING_AMEND".to_string();
        }
        Ok(result)
    }

    /// Records several cancels in one ledger batch. Ledger mode returns a
    /// pending result per order; the dispatcher performs the engine cancels and
    /// the ingestor applies the terminal events.
    pub async fn cancel_batch(
        &self,
        orders: Vec<CancelTicket>,
    ) -> Result<Vec<BatchOrderResult>, ApiError> {
        self.reject_options_mutation()?;
        if orders.is_empty() {
            return Err(ApiError::bad_request(
                "batch must contain at least one cancel",
            ));
        }
        if orders.len() > MAX_CANCEL_BATCH {
            return Err(ApiError::bad_request(format!(
                "batch must contain at most {MAX_CANCEL_BATCH} cancels"
            )));
        }
        let mut sequences = std::collections::HashSet::new();
        for order in &orders {
            if !sequences.insert(order.sequence) {
                return Err(ApiError::bad_request("duplicate sequence in batch"));
            }
        }

        if self.order_entry == OrderEntryMode::Ledger {
            if self.perp.is_some() {
                return self.cancel_perp_batch(orders).await;
            }
            if self.delivery.is_some() {
                return self.cancel_delivery_batch(orders).await;
            }
        }

        let Some(ledger) = self.ledger.as_ref() else {
            let mut results = Vec::with_capacity(orders.len());
            for order in orders {
                let result = self.cancel(order).await?;
                results.push(BatchOrderResult {
                    intent_id: result.intent_id.clone().unwrap_or_default(),
                    result,
                });
            }
            return Ok(results);
        };

        let mut intents = Vec::with_capacity(orders.len());
        for order in orders {
            let intent = if self.order_entry == OrderEntryMode::Ledger {
                let intent = ledger
                    .order_by_sequence_for_user(order.sequence, order.user_id)
                    .await?;
                if intent.user != order.user_id {
                    return Err(ApiError::conflict(
                        "not_order_owner",
                        format!("order {} belongs to user {}", order.sequence, intent.user),
                    ));
                }
                intent
            } else {
                self.ensure_order_owner(order.sequence, order.user_id)
                    .await?;
                ledger.order_by_sequence(order.sequence).await?
            };
            intents.push(intent);
        }
        let intent_ids: Vec<u128> = intents.iter().map(|intent| intent.id).collect();
        let responses = ledger.cancel_intents(&intent_ids).await?;
        self.invalidate_caches().await;
        let mut results = Vec::with_capacity(intents.len());
        for (intent, response) in intents.into_iter().zip(responses) {
            response?;
            results.push(BatchOrderResult {
                intent_id: intent.id.to_string(),
                result: self.ledger_pending_result(
                    intent.id,
                    intent.engine_sequence,
                    "pending_cancel",
                ),
            });
        }
        Ok(results)
    }

    /// Cancel several perp orders through one ledger `SubmitBatch` outcome
    /// per user shard; the dispatcher performs the engine cancels and the
    /// ingestor applies the terminal events.
    async fn cancel_perp_batch(
        &self,
        orders: Vec<CancelTicket>,
    ) -> Result<Vec<BatchOrderResult>, ApiError> {
        let perp = self.perp.as_ref().expect("perp checked");
        let mut intents = Vec::with_capacity(orders.len());
        for order in orders {
            let view = perp
                .order_by_sequence_for_user(order.sequence, order.user_id)
                .await?
                .ok_or_else(|| {
                    ApiError::new(
                        StatusCode::NOT_FOUND,
                        "order_not_found",
                        format!("no perp order for sequence {}", order.sequence),
                    )
                })?;
            if view.order.user != order.user_id {
                return Err(ApiError::conflict(
                    "not_order_owner",
                    format!(
                        "order {} belongs to user {}",
                        order.sequence, view.order.user
                    ),
                ));
            }
            if view.order.state.is_terminal() {
                return Err(ApiError::conflict(
                    "order_terminal",
                    format!("order {} is already terminal", order.sequence),
                ));
            }
            intents.push(view);
        }
        let ids: Vec<u128> = intents.iter().map(|view| view.order.id).collect();
        let outcomes = perp.cancel_intents(&ids).await;
        self.invalidate_caches().await;
        let outcomes = outcomes?;
        let mut results = Vec::with_capacity(intents.len());
        for (index, (view, outcome)) in intents.into_iter().zip(outcomes).enumerate() {
            outcome.map_err(|error| batch_item_error(index, error))?;
            results.push(BatchOrderResult {
                intent_id: view.order.id.to_string(),
                result: self.ledger_pending_result(
                    view.order.id,
                    view.order.engine_sequence,
                    "pending_cancel",
                ),
            });
        }
        Ok(results)
    }

    /// Cancel several delivery orders through one ledger `SubmitBatch` per
    /// user shard.
    async fn cancel_delivery_batch(
        &self,
        orders: Vec<CancelTicket>,
    ) -> Result<Vec<BatchOrderResult>, ApiError> {
        let delivery = self.delivery.as_ref().expect("delivery checked");
        let mut intents = Vec::with_capacity(orders.len());
        for order in orders {
            let view = delivery
                .order_by_sequence_for_user(order.sequence, order.user_id)
                .await?
                .ok_or_else(|| {
                    ApiError::new(
                        StatusCode::NOT_FOUND,
                        "order_not_found",
                        format!("no delivery order for sequence {}", order.sequence),
                    )
                })?;
            if view.order.user != order.user_id {
                return Err(ApiError::conflict(
                    "not_order_owner",
                    format!(
                        "order {} belongs to user {}",
                        order.sequence, view.order.user
                    ),
                ));
            }
            if view.order.state.is_terminal() {
                return Err(ApiError::conflict(
                    "order_terminal",
                    format!("order {} is already terminal", order.sequence),
                ));
            }
            intents.push(view);
        }
        let ids: Vec<u128> = intents.iter().map(|view| view.order.id).collect();
        let outcomes = delivery.cancel_intents(&ids).await;
        self.invalidate_caches().await;
        let outcomes = outcomes?;
        let mut results = Vec::with_capacity(intents.len());
        for (index, (view, outcome)) in intents.into_iter().zip(outcomes).enumerate() {
            outcome.map_err(|error| batch_item_error(index, error))?;
            results.push(BatchOrderResult {
                intent_id: view.order.id.to_string(),
                result: self.ledger_pending_result(
                    view.order.id,
                    view.order.engine_sequence,
                    "pending_cancel",
                ),
            });
        }
        Ok(results)
    }

    pub async fn amend(&self, request: AmendTicket) -> Result<OrderResult, ApiError> {
        self.reject_options_mutation()?;
        self.ensure_market_open()?;
        if self.perp.is_some() {
            return self.amend_perp(request).await;
        }
        if self.delivery.is_some() {
            return self.amend_delivery(request).await;
        }
        let old_sequence = request.sequence;
        let ledger_only = self.order_entry == OrderEntryMode::Ledger && self.ledger.is_some();
        if !ledger_only {
            self.ensure_order_owner(old_sequence, request.user_id)
                .await?;
        }
        let mut order = Order::new(request.side, request.price, Fixed::ZERO, old_sequence);
        if !ledger_only {
            order.symbol_id = self.symbol_id().await?;
        }

        let (ledger_amend, ledger_amend_terms) = if let Some(ledger) = &self.ledger {
            let intent = if ledger_only {
                let intent = ledger
                    .order_by_sequence_for_user(old_sequence, request.user_id)
                    .await?;
                if intent.user != request.user_id {
                    return Err(ApiError::conflict(
                        "not_order_owner",
                        format!("order {old_sequence} belongs to user {}", intent.user),
                    ));
                }
                intent
            } else {
                ledger.order_by_sequence(old_sequence).await?
            };
            order.side = engine_order_side(intent.side);
            order.price = intent.price;
            let new_price = request.new_price.unwrap_or(intent.price);
            let new_open = request.new_volume.unwrap_or_else(|| intent.open_volume());
            let symbol: SymbolConfig = self.symbol_config_cached().await?;
            validate_spot_order_terms(&symbol, new_price, new_open)?;
            let current_open = intent.open_volume();
            let current_principal = match intent.side {
                matchengine_ledger::types::OrderSide::Buy => {
                    Fixed::notional(intent.price, current_open).unwrap_or(intent.hold_amount)
                }
                matchengine_ledger::types::OrderSide::Sell => current_open,
            };
            let principal = match intent.side {
                matchengine_ledger::types::OrderSide::Buy => {
                    Fixed::notional(new_price, new_open).unwrap_or(intent.hold_amount)
                }
                matchengine_ledger::types::OrderSide::Sell => new_open,
            };
            // Preserve the existing fee/price-improvement reserve ratio while
            // allowing a reduction to release the difference.
            let scale = if current_principal > Fixed::ZERO {
                intent
                    .hold_amount
                    .checked_div(current_principal)
                    .unwrap_or(Fixed::from_units(1))
            } else {
                Fixed::from_units(1)
            };
            let new_hold = principal
                .checked_mul(scale)
                .unwrap_or(principal)
                .max(Fixed::from_units(1));
            ledger
                .amend_intent(intent.id, new_price, new_open, new_hold)
                .await?;
            self.invalidate_caches().await;
            // Ledger-only entry: the dispatcher performs the engine amend and
            // commits AckAmendDispatch/RejectAmend; the ingestor's ordered
            // Amended event confirms the pending terms and binds the new
            // sequence. The BFF only observes the durable result.
            if self.order_entry == OrderEntryMode::Ledger {
                let wait = Duration::from_millis(
                    request
                        .wait_ms
                        .unwrap_or(self.order_wait.as_millis() as u64)
                        .min(MAX_ORDER_WAIT_MS),
                );
                let view = match ledger.wait_for_amend(intent.id, wait).await {
                    Ok(view) => view,
                    Err(error) => {
                        let mut result = self.ledger_pending_result(
                            intent.id,
                            intent.engine_sequence,
                            "pending_amend",
                        );
                        result.error = Some(error.message);
                        return self.finish_amend(old_sequence, None, Ok(result));
                    }
                };
                let rejected = matches!(
                    view.amend,
                    Some(OutboxState::Dead | OutboxState::Quarantined)
                ) && !view.order.state.is_terminal();
                if rejected || view.order.pending_amend.is_some() || view.order.state.is_terminal()
                {
                    let intent_view = LedgerIntent {
                        order_id: intent.id,
                        state: view.order.state,
                    };
                    let mut result = self.ledger_result(&intent_view, &view);
                    if rejected {
                        result.error = Some("amend_rejected".to_string());
                        return self.finish_amend(old_sequence, None, Ok(result));
                    }
                    if view.order.pending_amend.is_some() && !view.order.state.is_terminal() {
                        result.state = Some("pending_amend".to_string());
                        result.status = "PENDING_AMEND".to_string();
                    }
                    return self.finish_amend(old_sequence, None, Ok(result));
                }
                let settled = view;
                let intent_view = LedgerIntent {
                    order_id: intent.id,
                    state: settled.order.state,
                };
                let result = self.ledger_result(&intent_view, &settled);
                let new_sequence = settled.order.engine_sequence;
                return self.finish_amend(old_sequence, new_sequence, Ok(result));
            }
            (Some(intent.id), Some((new_price, new_open, current_open)))
        } else {
            (None, None)
        };

        // Do not touch the leverage tag until the engine has answered. A
        // transport/timeout failure must leave the tag on the still-resting
        // order; only a completed write can move it.
        let engine_request_id = match (ledger_amend, ledger_amend_terms) {
            (Some(intent_id), Some((new_price, new_open, previous_open))) => engine_amend_key(
                &order,
                intent_id,
                previous_open,
                Some(new_price),
                Some(new_open),
            ),
            _ => amend_request_id(&order, None, request.new_price, request.new_volume),
        };
        let result = self
            .write(MatchEngineRequest::Amend {
                order,
                price: request.new_price,
                volume: request.new_volume,
                client_request_id: Some(engine_request_id),
            })
            .await;
        let rejected = result.as_ref().is_ok_and(|result| {
            result
                .events
                .iter()
                .any(|event| event.kind == MatchEventKind::Rejected)
        });
        if let (Some(ledger), Some(intent_id)) = (&self.ledger, ledger_amend) {
            match &result {
                Err(error) if is_definite_rejection(error) => {
                    let _ = ledger.reject_amend(intent_id).await;
                }
                Ok(result) if result.error.is_some() || rejected => {
                    let _ = ledger.reject_amend(intent_id).await;
                }
                _ => {}
            }
        }
        // `result.sequence` is the sequence consumed by the amend request, not
        // the resting order's identity: a same-price volume reduction keeps the
        // old sequence. Follow the `Amended` event instead, or the ledger will
        // bind the order to a sequence no fill can ever reference.
        let amended = result
            .as_ref()
            .ok()
            .and_then(|result| amended_sequence(result, old_sequence));
        let result = self.finish_amend(old_sequence, amended, result);
        if let (Some(ledger), Some(intent_id), Ok(result)) = (&self.ledger, ledger_amend, &result)
            && !rejected
            && result.error.is_none()
        {
            // Close the outbox record without confirming or binding: the
            // ingestor confirms the terms and binds the new sequence when the
            // replicated Amended event lands, after any earlier fill.
            if let Err(error) = ledger.ack_amend_dispatch(intent_id).await {
                eprintln!("ledger warning: amend ack failed for {intent_id}: {error}");
            }
        }
        result
    }

    /// Moves the demo-side leverage tag to the identity the engine gave the
    /// order on a successful amend. Split out so the failure path is directly
    /// testable.
    fn finish_amend(
        &self,
        old_sequence: u64,
        amended: Option<u64>,
        result: Result<OrderResult, ApiError>,
    ) -> Result<OrderResult, ApiError> {
        let result = result?;
        let accepted = result.error.is_none()
            && !result
                .events
                .iter()
                .any(|event| event.kind == MatchEventKind::Rejected);
        if let Some(leverage) = self.take_leverage(old_sequence) {
            let target = if accepted {
                amended.unwrap_or(old_sequence)
            } else {
                old_sequence
            };
            self.restore_leverage(target, leverage);
        }
        Ok(result)
    }

    pub async fn configure_symbol(&self, config: SymbolConfig) -> Result<OrderResult, ApiError> {
        if self.sequence().await? > 0 {
            return Err(ApiError::conflict(
                "symbol_locked",
                "trading has started; the symbol configuration is locked",
            ));
        }
        config
            .validate()
            .map_err(|error| ApiError::bad_request(error.to_string()))?;
        self.write(MatchEngineRequest::ConfigureSymbol { config })
            .await
    }

    async fn write_raw(&self, request: MatchEngineRequest) -> Result<EngineWriteResult, ApiError> {
        let clears_symbol_cache = matches!(&request, MatchEngineRequest::ConfigureSymbol { .. });
        let result = self.client.write(&request).await;
        if let Ok(response) = &result {
            self.min_applied
                .fetch_max(response.log_index, Ordering::AcqRel);
        }
        if clears_symbol_cache {
            *self.symbol_cache.lock().await = None;
        }
        // Any write attempt may have changed the ledger; never serve a stale
        // cached snapshot to the desk that just submitted it.
        self.invalidate_caches().await;
        result
    }

    async fn write(&self, request: MatchEngineRequest) -> Result<OrderResult, ApiError> {
        let kind = write_kind(&request);
        let response = self.write_raw(request).await?;
        let status = engine_response_status(kind, &response.response);
        Ok(order_result(response, &self.id, self.product, status))
    }

    async fn symbol_id(&self) -> Result<u32, ApiError> {
        self.read_text("symbol_id")
            .await?
            .parse()
            .map_err(|error| ApiError::decode(format!("symbol_id: {error}")))
    }

    async fn sequence(&self) -> Result<u64, ApiError> {
        self.read_text("orderbook_sequence")
            .await?
            .parse()
            .map_err(|error| ApiError::decode(format!("orderbook_sequence: {error}")))
    }

    async fn read_text(&self, key: &str) -> Result<String, ApiError> {
        let min = self.min_applied.load(Ordering::Acquire);
        if min > 0 {
            self.client.read_at(key, Some(min)).await
        } else {
            self.client.read(key).await
        }
    }

    async fn read_json<T: DeserializeOwned>(&self, key: &str) -> Result<T, ApiError> {
        let raw = self.read_text(key).await?;
        serde_json::from_str(&raw)
            .map_err(|error| ApiError::decode(format!("{key} decode failed: {error}")))
    }

    /// Linearizable engine order read by sequence. Used to verify ownership
    /// before cancelling an unbound legacy/orphan resting order.
    pub(crate) async fn engine_order_linearizable(
        &self,
        sequence: u64,
    ) -> Result<Option<Order>, ApiError> {
        let key = format!("orderbook_order:{sequence}");
        let raw = self.client.read_linearizable(&key).await?;
        if raw.is_empty() || raw == "null" {
            return Ok(None);
        }
        serde_json::from_str(&raw)
            .map(Some)
            .map_err(|error| ApiError::decode(format!("{key}: {error}")))
    }

    async fn cancel_unbound_engine_order(
        &self,
        sequence: u64,
        user_id: u64,
    ) -> Result<OrderResult, ApiError> {
        let Some(mut order) = self.engine_order_linearizable(sequence).await? else {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                "order_not_found",
                format!("order {sequence} is not resting in the engine"),
            ));
        };
        if order.owner_id != Some(user_id) {
            return Err(ApiError::conflict(
                "not_order_owner",
                format!(
                    "order {sequence} belongs to user {}",
                    order.owner_id.unwrap_or(0)
                ),
            ));
        }
        order.symbol_id = self.symbol_id().await?;
        let side = match order.side {
            OrderSide::Buy => "buy",
            OrderSide::Sell => "sell",
        };
        let client_request_id = format!(
            "cancel-orphan:{}:{}:{side}:{}",
            self.id,
            sequence,
            order.price.raw()
        );
        let result = self
            .write(MatchEngineRequest::Cancel {
                order,
                client_request_id: Some(client_request_id),
            })
            .await?;
        if result.error.is_none() {
            self.invalidate_caches().await;
        }
        Ok(result)
    }

    async fn read_optional_fixed(&self, key: &str) -> Result<Option<Fixed>, ApiError> {
        let raw = self.read_text(key).await?;
        if raw.is_empty() || raw == "null" {
            return Ok(None);
        }
        raw.parse()
            .map(Some)
            .map_err(|error| ApiError::decode(format!("{key}: {error}")))
    }
}

/// The demo server's engine targets. Each target is one symbol on one engine
/// cluster. Every instance serves every user: the process is stateless with
/// respect to users, so Kubernetes can load-balance across identical replicas.
///
/// The target set is reloadable: the operator mounts a dynamic options target
/// file that is merged with the static `targets.json`, so a new daily date does
/// not roll the BFF (#56/D2). In-flight requests keep their `Arc<EngineBackend>`.
pub struct DemoApp {
    targets: std::sync::RwLock<Vec<Arc<EngineBackend>>>,
    default_mode: OrderEntryMode,
    order_wait: Duration,
    /// Last applied dynamic catalog revision. A reverted ConfigMap cannot move
    /// the live target set backwards (#53d).
    catalog_revision: AtomicU64,
    /// Shared per-identity REST rate-limit counters (#63l).
    rate_limiter: crate::rate_limit::RateLimiter,
    /// Wakes the background phase refresher; request paths never await the
    /// ledger fan-out.
    phase_refresh: Notify,
    /// Atomic target count/readiness shared with the dedicated health server.
    health: Arc<crate::health::HealthState>,
    /// Process-local per-hop latency histograms.
    latency: Arc<LatencyMetrics>,
    /// Options overview/order response bodies cached until their ledger
    /// applied sequence (or the target catalog revision) changes.
    pub(crate) options_read_cache: std::sync::Mutex<crate::options_api::OptionsReadCache>,
    /// Serialized `/api/v1/backends` response and state cached against options
    /// ledger sequence, effective phases and delivery/options status
    /// fingerprints.
    backends_cache: AsyncMutex<Option<CachedBackends>>,
    /// Serialized full state responses (`include_backends=true`) shared by
    /// short poll bursts behind one per-query async slot.
    state_full_json_cache: StateFullJsonCache,
}

/// Asset codes known to the spot wallet: every spot pair contributes both
/// legs; a perpetual target contributes its quote collateral (USDT); options
/// targets use the quote asset of the shared spot/perp pair. Kept pure so the
/// aggregation contract is unit-testable without a live ledger.
pub(crate) fn spot_wallet_asset_codes(
    targets: &[std::sync::Arc<EngineBackend>],
    current: &[String],
) -> Vec<String> {
    let mut codes: Vec<String> = current
        .iter()
        .map(|code| code.trim().to_string())
        .filter(|code| !code.is_empty())
        .collect();
    let mut add = |code: &str| {
        let code = code.trim();
        if !code.is_empty()
            && !codes
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(code))
        {
            codes.push(code.to_string());
        }
    };
    for target in targets {
        let pair = target
            .label
            .split_whitespace()
            .next()
            .unwrap_or("")
            .split_once('/');
        let Some((base, quote)) = pair else { continue };
        match target.product {
            Product::Spot => {
                add(base);
                add(quote);
            }
            Product::Perpetual => add(quote),
            Product::Options => {}
            Product::Delivery => add(base),
        }
    }
    codes
}

impl DemoApp {
    #[cfg(test)]
    pub fn new(targets: Vec<TargetSpec>) -> Self {
        Self::new_with_config(
            targets,
            OrderEntryMode::Auto,
            Duration::from_millis(DEFAULT_ORDER_WAIT_MS),
        )
    }

    pub fn new_with_config(
        targets: Vec<TargetSpec>,
        default_mode: OrderEntryMode,
        order_wait: Duration,
    ) -> Self {
        assert!(
            !targets.is_empty(),
            "at least one engine target is required"
        );
        let latency = LatencyMetrics::shared();
        let backends = Self::build_backends(&latency, targets, default_mode, order_wait);
        let health = crate::health::HealthState::new(backends.len());
        Self {
            targets: std::sync::RwLock::new(backends),
            default_mode,
            order_wait,
            catalog_revision: AtomicU64::new(0),
            rate_limiter: crate::rate_limit::RateLimiter::shared_default(),
            phase_refresh: Notify::new(),
            health,
            latency,
            options_read_cache: std::sync::Mutex::new(Default::default()),
            backends_cache: AsyncMutex::new(None),
            state_full_json_cache: std::sync::Mutex::new(HashMap::new()),
        }
    }

    /// Builds one backend per target, sharing one lazy options-ledger client
    /// per ledger address across the whole option chain.
    fn build_backends(
        latency: &Arc<LatencyMetrics>,
        targets: Vec<TargetSpec>,
        default_mode: OrderEntryMode,
        order_wait: Duration,
    ) -> Vec<Arc<EngineBackend>> {
        let mut options_clients = HashMap::new();
        targets
            .into_iter()
            .map(|target| {
                Arc::new(EngineBackend::new_with_config_and_clients(
                    target,
                    default_mode,
                    order_wait,
                    &mut options_clients,
                    latency.clone(),
                ))
            })
            .collect()
    }

    pub fn target_count(&self) -> usize {
        self.health.targets()
    }

    pub(crate) fn catalog_revision(&self) -> u64 {
        self.catalog_revision.load(Ordering::Acquire)
    }

    pub fn health_state(&self) -> Arc<crate::health::HealthState> {
        self.health.clone()
    }

    pub fn ready_payload(&self) -> (bool, serde_json::Value) {
        if self.health.is_draining() {
            return (false, json!({"ready": false, "draining": true}));
        }
        let ready = self.health.ready();
        let targets = self.target_count();
        if ready {
            (true, json!({"ready": true, "targets": targets}))
        } else {
            (false, json!({"ready": false}))
        }
    }

    pub(crate) fn rate_limiter(&self) -> &crate::rate_limit::RateLimiter {
        &self.rate_limiter
    }

    /// Shared per-hop latency histograms for `/metrics` and `/latency/status`.
    pub fn latency(&self) -> &Arc<LatencyMetrics> {
        &self.latency
    }

    /// Builds a new target set and swaps it atomically only after every
    /// backend is constructed. Duplicate ids are rejected before the swap, so
    /// an invalid dynamic file keeps the old set serving traffic.
    #[cfg(test)]
    pub fn reload_targets(&self, targets: Vec<TargetSpec>) -> Result<(), String> {
        self.reload_targets_at(targets, 0)
    }

    /// Reloads a dynamic catalog only when its root revision is not older than
    /// the applied one. `0` means an unversioned file and is always accepted.
    pub fn reload_targets_at(&self, targets: Vec<TargetSpec>, revision: u64) -> Result<(), String> {
        let previous = self.catalog_revision.load(Ordering::Acquire);
        if revision > 0 && previous > 0 && revision < previous {
            return Err(format!(
                "catalog revision {revision} is older than the applied revision {previous}"
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        for target in &targets {
            if target.id.trim().is_empty() {
                return Err("each target needs a non-empty unique id".to_string());
            }
            if !seen.insert(target.id.clone()) {
                return Err(format!("duplicate target id {}", target.id));
            }
            if target.engine.trim().is_empty() {
                return Err(format!(
                    "target {} needs a non-empty engine address",
                    target.id
                ));
            }
            MarketCalendar::from_option(target.market_hours.clone())
                .map_err(|error| format!("target {} invalid marketHours: {error}", target.id))?;
        }
        let next = Self::build_backends(&self.latency, targets, self.default_mode, self.order_wait);
        *self
            .targets
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = next;
        self.health.set_targets(self.targets().len());
        if revision > previous {
            self.catalog_revision.store(revision, Ordering::Release);
        }
        self.invalidate_read_caches();
        if let Ok(mut cache) = self.backends_cache.try_lock() {
            *cache = None;
        }
        self.trigger_phase_refresh();
        Ok(())
    }

    /// True while any ledger-backed target needs a phase refresh.
    pub fn phase_refresh_needed(&self) -> bool {
        self.targets
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .any(|target| target.phase_needs_refresh())
    }

    /// Schedules a background phase refresh when a target's cached phase is
    /// stale. Request handlers call this instead of awaiting a fan-out over
    /// every target ledger, so a slow or unreachable ledger cannot stall
    /// `/api/v1/backends`, `/api/v1/state` or the exchange-info catalogue.
    pub fn trigger_phase_refresh(&self) {
        if self.phase_refresh_needed() {
            self.phase_refresh.notify_one();
        }
    }

    /// Background worker for ledger phase overlays. Started by `main`; tests
    /// drive `refresh_effective_phases_forced` directly.
    pub async fn run_phase_refresher(self: Arc<Self>) {
        loop {
            self.phase_refresh.notified().await;
            while self.phase_refresh_needed() {
                self.refresh_effective_phases().await;
            }
        }
    }

    /// Refreshes every target whose effective phase depends on a replicated
    /// ledger gate, with bounded concurrency. Targets without a ledger are
    /// skipped without I/O.
    pub async fn refresh_effective_phases(&self) {
        use futures::StreamExt;
        let targets = self.targets();
        let refresh = futures::stream::iter(targets.into_iter().map(|target| async move {
            target.refresh_effective_phase(false).await;
        }))
        .buffer_unordered(16);
        futures::pin_mut!(refresh);
        while refresh.next().await.is_some() {}
    }

    /// Test helper that bypasses the phase-probe TTL so gate transitions are
    /// deterministic without sleeps.
    #[cfg(test)]
    pub async fn refresh_effective_phases_forced(&self) {
        use futures::StreamExt;
        let targets = self.targets();
        let refresh = futures::stream::iter(targets.into_iter().map(|target| async move {
            target.refresh_effective_phase(true).await;
        }))
        .buffer_unordered(16);
        futures::pin_mut!(refresh);
        while refresh.next().await.is_some() {}
    }

    fn backends_from_targets(targets: Vec<BackendInfo>) -> BackendsState {
        BackendsState {
            spot: targets
                .iter()
                .find(|target| target.product == Product::Spot)
                .cloned(),
            perpetual: targets
                .iter()
                .find(|target| target.product == Product::Perpetual)
                .cloned(),
            options: targets
                .iter()
                .find(|target| target.product == Product::Options)
                .cloned(),
            delivery: targets
                .iter()
                .find(|target| target.product == Product::Delivery)
                .cloned(),
            targets,
        }
    }

    pub fn backends(&self) -> BackendsState {
        let current = self.targets();
        let targets: Vec<BackendInfo> = current.iter().map(|target| target.info()).collect();
        Self::backends_from_targets(targets)
    }

    /// Async catalog read with effective precision/terms resolved from the
    /// replicated symbol config or option contract when the target file
    /// omitted them (#63g), and with option tradingStatus resolved from the
    /// replicated contract status (#64b). One `contracts()` read per options
    /// ledger seeds every target's metadata cache.
    pub async fn backends_resolved(&self) -> BackendsState {
        use futures::StreamExt;
        let current = self.targets();
        let mut ledger_clients: Vec<(String, OptionLedgerClient)> = Vec::new();
        for target in &current {
            if let Some(options) = target.options() {
                let addr = options.ledger_addr().to_string();
                if !ledger_clients.iter().any(|(existing, _)| *existing == addr) {
                    ledger_clients.push((addr, options.client().clone()));
                }
            }
        }
        let mut ledger_specs: HashMap<String, HashMap<u32, OptionContractSpec>> = HashMap::new();
        for (addr, client) in ledger_clients {
            let specs = tokio::time::timeout(
                crate::options_flow::CATALOG_CONTRACT_READ_TIMEOUT,
                client.contracts(),
            )
            .await;
            if let Ok(Ok(specs)) = specs {
                ledger_specs.insert(
                    addr,
                    specs
                        .into_iter()
                        .map(|spec| (spec.contract_id, spec))
                        .collect(),
                );
            }
        }
        for target in &current {
            if let Some(options) = target.options()
                && let Some(spec) = ledger_specs
                    .get(options.ledger_addr())
                    .and_then(|specs| specs.get(&options.contract_id()))
            {
                options.remember_contract(spec).await;
            }
        }
        let targets: Vec<BackendInfo> = futures::stream::iter(current.into_iter().map(|target| {
            let spec = target.options().and_then(|options| {
                ledger_specs
                    .get(options.ledger_addr())
                    .and_then(|specs| specs.get(&options.contract_id()))
                    .cloned()
            });
            async move {
                let mut info = target.info_resolved_with_spec(spec.as_ref()).await;
                if target.product == Product::Delivery
                    && let Some(delivery) = target.delivery()
                {
                    let contract =
                        tokio::time::timeout(Duration::from_millis(750), delivery.contract()).await;
                    if let Ok(Ok(Some(contract))) = contract {
                        info.apply_delivery_contract(&contract);
                    }
                }
                info
            }
        }))
        .buffered(16)
        .collect()
        .await;
        Self::backends_from_targets(targets)
    }

    pub(crate) fn targets(&self) -> Vec<Arc<EngineBackend>> {
        self.targets
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Resolves a Binance spot `symbol` (for example `BTCUSDT` or `btc/usdt`)
    /// to the configured spot target id. The `/api/v3` surface is spot-only;
    /// perpetual entry uses `/demo/api` targets.
    pub(crate) fn backend_by_symbol(&self, symbol: &str) -> Result<Arc<EngineBackend>, ApiError> {
        let normalized = normalize_symbol(symbol);
        if normalized.is_empty() {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid_symbol",
                "Invalid symbol.",
            ));
        }
        self.targets()
            .iter()
            .filter(|target| target.product == Product::Spot)
            .find(|target| {
                normalize_symbol(&target.id) == normalized
                    || normalize_symbol(&target.label) == normalized
            })
            .cloned()
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "invalid_symbol",
                    format!("Invalid symbol: {symbol}"),
                )
            })
    }

    /// Resolve an options target by its configured target id. An empty id
    /// selects the first options target so a single-contract demo does not
    /// need to repeat it on every request.
    pub(crate) fn options_backend(&self, target: &str) -> Result<Arc<EngineBackend>, ApiError> {
        let is_options = |backend: &&Arc<EngineBackend>| backend.product == Product::Options;
        let targets = self.targets();
        if target.trim().is_empty() {
            return targets
                .iter()
                .find(is_options)
                .cloned()
                .ok_or_else(|| ApiError::not_configured("no options target is configured"));
        }
        targets
            .iter()
            .filter(is_options)
            .find(|backend| {
                backend.id == target
                    || backend
                        .options_symbol
                        .as_deref()
                        .is_some_and(|symbol| symbol.eq_ignore_ascii_case(target))
            })
            .cloned()
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "unknown_target",
                    format!("unknown options target {target:?}"),
                )
            })
    }

    /// Resolve the options target that serves a Binance option symbol.
    pub(crate) async fn options_backend_by_symbol(
        &self,
        symbol: &str,
    ) -> Result<Arc<EngineBackend>, ApiError> {
        let targets = self
            .targets()
            .into_iter()
            .filter(|target| target.product == Product::Options)
            .collect::<Vec<_>>();
        if let Some(backend) = targets.iter().find(|backend| {
            backend
                .options_symbol
                .as_deref()
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(symbol))
        }) {
            return Ok(backend.clone());
        }
        // Compatibility with target files rendered before the series terms
        // were added: probe only those targets, never the catalog-backed ones.
        for backend in targets
            .into_iter()
            .filter(|backend| backend.options_symbol.is_none())
        {
            let Some(options) = backend.options() else {
                continue;
            };
            let Ok(spec) = options.contract().await else {
                continue;
            };
            if crate::options_flow::parse_option_symbol(symbol, backend.options_underlying(), &spec)
                .is_ok()
            {
                return Ok(backend);
            }
        }
        Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_symbol",
            format!("invalid or unknown option symbol {symbol:?}"),
        ))
    }

    pub(crate) fn backend(&self, target: &str) -> Result<Arc<EngineBackend>, ApiError> {
        let targets = self.targets();
        if target.is_empty() {
            return targets
                .first()
                .cloned()
                .ok_or_else(|| ApiError::not_configured("no order-system target is configured"));
        }
        targets
            .iter()
            .find(|backend| {
                backend.id == target
                    || (backend.product == Product::Options
                        && backend
                            .options_symbol
                            .as_deref()
                            .is_some_and(|symbol| symbol.eq_ignore_ascii_case(target)))
                    || (backend.product == Product::Delivery
                        && (backend.public_id().eq_ignore_ascii_case(target)
                            || backend.public_symbol().eq_ignore_ascii_case(target)
                            || backend
                                .delivery_display_alias
                                .as_deref()
                                .is_some_and(|alias| alias.eq_ignore_ascii_case(target))))
            })
            .cloned()
            .ok_or_else(|| {
                ApiError::bad_request(format!(
                    "unknown order-system target {target}; configured targets: {}",
                    targets
                        .iter()
                        .map(|backend| backend.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })
    }

    #[cfg(test)]
    pub async fn state(
        &self,
        target: &str,
        depth: usize,
        user_id: Option<u64>,
        include_backends: bool,
    ) -> Result<StateResponse, ApiError> {
        self.state_with_fresh(target, depth, user_id, include_backends, false)
            .await
    }

    /// Read one desk snapshot. `fresh` bypasses and repopulates the cached
    /// state/book snapshots for post-write reconciliation (`?fresh=1`).
    pub async fn state_with_fresh(
        &self,
        target: &str,
        depth: usize,
        user_id: Option<u64>,
        include_backends: bool,
        fresh: bool,
    ) -> Result<StateResponse, ApiError> {
        self.trigger_phase_refresh();
        let backend = self.backend(target)?;
        let (state_result, perp_result, backend_info, backends) = tokio::join!(
            backend.state(depth, user_id, fresh),
            backend.perp_view(user_id.unwrap_or(0)),
            backend.info_resolved(),
            async {
                if include_backends {
                    Some(self.backends_resolved_cached(fresh).await)
                } else {
                    None
                }
            },
        );
        let (state, _) = state_result?;
        let perp = perp_result?;
        Ok(build_state_response(
            backend.public_id(),
            backend.target_id().to_string(),
            backend.product,
            backend_info,
            backends,
            state,
            perp,
        ))
    }

    /// Serialized `/api/v1/state` response for the HTTP handler. Responses
    /// share cached JSON bytes for short poll bursts (`include_backends=false`
    /// per backend/query, full responses per target/query); `fresh=1` bypasses
    /// both JSON and state caches.
    pub async fn state_json_with_fresh(
        &self,
        target: &str,
        depth: usize,
        user_id: Option<u64>,
        include_backends: bool,
        fresh: bool,
    ) -> Result<Bytes, ApiError> {
        self.trigger_phase_refresh();
        let backend = self.backend(target)?;
        if !include_backends {
            return backend.state_json_compact(depth, user_id, fresh).await;
        }
        let depth = depth.clamp(1, 200);
        let key = (backend.public_id(), depth, user_id);
        let slot = {
            let mut map = self
                .state_full_json_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if map.len() >= MAX_STATE_FULL_JSON_CACHE_ENTRIES && !map.contains_key(&key) {
                map.clear();
            }
            map.entry(key)
                .or_insert_with(|| Arc::new(AsyncMutex::new(None)))
                .clone()
        };
        let mut guard = slot.lock().await;
        if !fresh
            && let Some(cached) = guard.as_ref()
            && cached.fetched_at.elapsed() < STATE_FULL_JSON_CACHE_TTL
        {
            return Ok(cached.bytes.clone());
        }
        let response = self
            .state_with_fresh(target, depth, user_id, true, fresh)
            .await?;
        let bytes = Bytes::from(
            serde_json::to_vec(&response)
                .map_err(|error| ApiError::decode(format!("state json: {error}")))?,
        );
        *guard = Some(CachedPollJson {
            fetched_at: Instant::now(),
            bytes: bytes.clone(),
        });
        Ok(bytes)
    }

    /// Cached resolved backend catalog shared by `/api/v1/backends` and the
    /// full `/api/v1/state` view. A short TTL coalesces poll bursts, then the
    /// previous entry is revalidated against the options/delivery ledger
    /// sequences, target phases and catalog revision before rebuilding.
    pub(crate) async fn backends_resolved_cached(&self, fresh: bool) -> BackendsState {
        let mut cache = self.backends_cache.lock().await;
        if !fresh
            && let Some(cached) = cache.as_ref()
            && cached.fetched_at.elapsed() < BACKENDS_JSON_CACHE_TTL
        {
            return cached.state.clone();
        }
        let token = self.backends_token().await;
        if !fresh
            && let Some(token) = token.as_deref()
            && let Some(cached) = cache.as_mut()
            && cached.token == token
        {
            cached.fetched_at = Instant::now();
            return cached.state.clone();
        }
        let state = self.backends_resolved().await;
        if let Some(token) = token {
            let bytes = Bytes::from(serde_json::to_vec(&state).unwrap_or_default());
            *cache = Some(CachedBackends {
                fetched_at: Instant::now(),
                token,
                state: state.clone(),
                bytes,
            });
        }
        state
    }

    /// Serialized `/api/v1/backends` catalog cached against the options and
    /// delivery ledger applied sequences, target phases and catalog revision.
    /// The shared async slot coalesces concurrent catalog polls; a failed
    /// sequence probe skips the cache rather than failing the read.
    pub(crate) async fn backends_json_resolved(&self) -> Result<Bytes, ApiError> {
        let mut cache = self.backends_cache.lock().await;
        if let Some(cached) = cache.as_ref()
            && cached.fetched_at.elapsed() < BACKENDS_JSON_CACHE_TTL
        {
            return Ok(cached.bytes.clone());
        }
        let token = self.backends_token().await;
        if let Some(token) = token.as_deref()
            && let Some(cached) = cache.as_mut()
            && cached.token == token
        {
            cached.fetched_at = Instant::now();
            return Ok(cached.bytes.clone());
        }
        let state = self.backends_resolved().await;
        let bytes = Bytes::from(
            serde_json::to_vec(&state)
                .map_err(|error| ApiError::decode(format!("backends json: {error}")))?,
        );
        if let Some(token) = token {
            *cache = Some(CachedBackends {
                fetched_at: Instant::now(),
                token,
                state,
                bytes: bytes.clone(),
            });
        }
        Ok(bytes)
    }

    /// Public `/api/v1/backends` projection: strips internal engine/ledger
    /// addresses, target ids and order-entry modes that the terminal never
    /// needs. The embedded demo WebUI keeps the full `/demo/api/backends`
    /// catalog for local operator diagnostics.
    pub(crate) async fn backends_json_public(&self) -> Result<Bytes, ApiError> {
        let state = self.backends_resolved_cached(false).await;
        let mut value = serde_json::to_value(&state)
            .map_err(|error| ApiError::decode(format!("backends json: {error}")))?;
        strip_internal_backend_fields(&mut value);
        serde_json::to_vec(&value)
            .map(Bytes::from)
            .map_err(|error| ApiError::decode(format!("backends json: {error}")))
    }

    async fn backends_token(&self) -> Option<String> {
        let mut token = format!("rv{}", self.catalog_revision());
        for (addr, client) in crate::options_api::option_ledger_handles(self) {
            let seq = crate::options_api::options_ledger_seq_cached(self, &addr, &client).await?;
            token.push_str(&format!("|opt:{addr}={seq}"));
        }
        for target in self.targets() {
            token.push_str(&format!(
                "|{}={}",
                target.public_id(),
                target.effective_phase()
            ));
            if let Some(delivery) = target.delivery() {
                let seq = tokio::time::timeout(Duration::from_millis(250), delivery.ledger_seq())
                    .await
                    .ok()?
                    .ok()?;
                token.push_str(&format!("|del:{}={seq}", delivery.target()));
            }
        }
        Some(token)
    }

    /// Clears the serialized full-state entries for one target after a local
    /// write. Backend-level JSON/state/book caches are already invalidated by
    /// the backend write path; unrelated targets and ledger-read caches are
    /// left untouched so a hot single-target write path does not contend on
    /// every global cache lock.
    fn invalidate_target_read_caches(&self, backend: &EngineBackend) {
        let target = backend.public_id();
        self.state_full_json_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(key_target, _, _), _| key_target != &target);
    }

    /// Clears process-local read caches after a local mutation so read-your-
    /// writes is immediate even for short poll-coalesced response bodies.
    pub(crate) fn invalidate_read_caches(&self) {
        self.options_read_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.state_full_json_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        for backend in self.targets() {
            backend.invalidate_json_caches();
        }
    }

    pub async fn book(&self, target: &str, limit: usize) -> Result<FullBookResponse, ApiError> {
        self.backend(target)?.book(limit).await
    }

    /// Create a durable collateral transfer between the spot, perp and options
    /// accounts. The bridge workers process it asynchronously; this call only
    /// creates the replicated record(s) and returns their ids/states. A
    /// perp<->options route is two spot-hub legs and waits for the source leg
    /// before creating the destination leg.
    pub async fn wallet_transfer(
        &self,
        ticket: WalletTransferTicket,
    ) -> Result<WalletTransferResult, ApiError> {
        if ticket.amount <= Fixed::ZERO {
            return Err(ApiError::bad_request(
                "wallet transfer amount must be positive",
            ));
        }
        let (from, to) = self.transfer_accounts(&ticket)?;
        if from == to {
            return Err(ApiError::bad_request(
                "wallet transfer source and destination must differ",
            ));
        }
        let client_transfer_id = ticket
            .client_transfer_id
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(default_wallet_transfer_ref);

        match (from, to) {
            (TransferAccount::Spot, TransferAccount::Perp)
            | (TransferAccount::Perp, TransferAccount::Spot) => {
                let perp = self.transfer_backend(TransferAccount::Perp, &ticket.target)?;
                self.single_perp_transfer(&ticket, perp.as_ref(), from, to, &client_transfer_id)
                    .await
            }
            (TransferAccount::Spot, TransferAccount::Options)
            | (TransferAccount::Options, TransferAccount::Spot) => {
                let options = self.transfer_backend(TransferAccount::Options, &ticket.target)?;
                self.single_options_transfer(
                    &ticket,
                    options.as_ref(),
                    from,
                    to,
                    &client_transfer_id,
                )
                .await
            }
            (TransferAccount::Spot, TransferAccount::Delivery)
            | (TransferAccount::Delivery, TransferAccount::Spot) => {
                let delivery = self.transfer_backend(TransferAccount::Delivery, &ticket.target)?;
                self.single_delivery_transfer(
                    &ticket,
                    delivery.as_ref(),
                    from,
                    to,
                    &client_transfer_id,
                )
                .await
            }
            (TransferAccount::Perp, TransferAccount::Options)
            | (TransferAccount::Options, TransferAccount::Perp) => {
                let perp = self.transfer_backend(TransferAccount::Perp, &ticket.target)?;
                let options = self.transfer_backend(TransferAccount::Options, &ticket.target)?;
                self.hub_transfer(
                    &ticket,
                    perp.as_ref(),
                    options.as_ref(),
                    from,
                    to,
                    &client_transfer_id,
                )
                .await
            }
            _ => Err(ApiError::bad_request("unsupported wallet transfer route")),
        }
    }

    /// Resolve a ticket to a source/destination pair. Without `from`/`to`,
    /// keep the original `target` + `direction` contract: deposit moves spot
    /// into the derivative account, withdraw returns it to spot.
    fn transfer_accounts(
        &self,
        ticket: &WalletTransferTicket,
    ) -> Result<(TransferAccount, TransferAccount), ApiError> {
        match (ticket.from.as_deref(), ticket.to.as_deref()) {
            (Some(from), Some(to)) => {
                Ok((TransferAccount::parse(from)?, TransferAccount::parse(to)?))
            }
            (None, None) => {
                let direction = match ticket.direction.as_str() {
                    "deposit" => BridgeDirection::Deposit,
                    "withdraw" => BridgeDirection::Withdraw,
                    other => {
                        return Err(ApiError::bad_request(format!(
                            "invalid wallet direction {other:?}; expected deposit or withdraw"
                        )));
                    }
                };
                let backend = self.backend(&ticket.target)?;
                let account = match backend.product {
                    Product::Perpetual if backend.perp.is_some() => TransferAccount::Perp,
                    Product::Options if backend.options.is_some() => TransferAccount::Options,
                    Product::Delivery if backend.delivery.is_some() => TransferAccount::Delivery,
                    _ => {
                        return Err(ApiError::bad_request(
                            "wallet transfers with direction require a perpetual, options or delivery target",
                        ));
                    }
                };
                Ok(match direction {
                    BridgeDirection::Deposit => (TransferAccount::Spot, account),
                    BridgeDirection::Withdraw => (account, TransferAccount::Spot),
                })
            }
            _ => Err(ApiError::bad_request(
                "wallet transfer needs both from and to, or neither",
            )),
        }
    }

    /// Pick the configured backend for one account. `preferred` is an optional
    /// public target id from the ticket: the option symbol for an options
    /// target, the target id otherwise.
    fn transfer_backend(
        &self,
        account: TransferAccount,
        preferred: &str,
    ) -> Result<Arc<EngineBackend>, ApiError> {
        let targets = self.targets();
        if !preferred.is_empty()
            && let Some(backend) = targets.iter().find(|backend| {
                backend.public_id().eq_ignore_ascii_case(preferred)
                    && Self::matches_account(backend, account)
            })
        {
            return Ok(backend.clone());
        }
        targets
            .iter()
            .find(|backend| Self::matches_account(backend, account))
            .cloned()
            .ok_or_else(|| {
                ApiError::bad_request(format!(
                    "wallet transfer needs a configured {} account",
                    account.as_str()
                ))
            })
    }

    fn matches_account(backend: &EngineBackend, account: TransferAccount) -> bool {
        match account {
            TransferAccount::Spot => backend.product == Product::Spot,
            TransferAccount::Perp => {
                backend.product == Product::Perpetual && backend.perp.is_some()
            }
            TransferAccount::Options => {
                backend.product == Product::Options && backend.options.is_some()
            }
            TransferAccount::Delivery => {
                backend.product == Product::Delivery && backend.delivery.is_some()
            }
        }
    }

    async fn single_perp_transfer(
        &self,
        ticket: &WalletTransferTicket,
        backend: &EngineBackend,
        from: TransferAccount,
        to: TransferAccount,
        client_ref: &str,
    ) -> Result<WalletTransferResult, ApiError> {
        let perp = backend
            .perp
            .as_ref()
            .ok_or_else(|| ApiError::bad_request("perp ledger is not configured"))?;
        let direction = if from == TransferAccount::Spot {
            BridgeDirection::Deposit
        } else {
            BridgeDirection::Withdraw
        };
        let transfer_id = wallet_transfer_id(ticket.user_id, &backend.id, client_ref);
        let transfer = perp
            .begin_transfer(transfer_id, ticket.user_id, ticket.amount, direction)
            .await?;
        let leg = WalletTransferLeg {
            account: TransferAccount::Perp.as_str().to_string(),
            target: backend.public_id(),
            direction: direction.as_str().to_string(),
            transfer_id: transfer.transfer_id.to_string(),
            state: transfer.state.as_str().to_string(),
            amount: ticket.amount,
            asset: transfer.asset,
        };
        Ok(wallet_transfer_result(
            ticket.user_id,
            client_ref.to_string(),
            from,
            to,
            vec![leg],
            String::new(),
            false,
        ))
    }

    async fn single_options_transfer(
        &self,
        ticket: &WalletTransferTicket,
        backend: &EngineBackend,
        from: TransferAccount,
        to: TransferAccount,
        client_ref: &str,
    ) -> Result<WalletTransferResult, ApiError> {
        let options = backend
            .options
            .as_ref()
            .ok_or_else(|| ApiError::bad_request("options ledger is not configured"))?;
        let direction = if from == TransferAccount::Spot {
            OptionBridgeDirection::Deposit
        } else {
            OptionBridgeDirection::Withdraw
        };
        let (transfer_id, state, asset) = options
            .begin_collateral_transfer(ticket.user_id, ticket.amount, direction, client_ref)
            .await?;
        let leg = WalletTransferLeg {
            account: TransferAccount::Options.as_str().to_string(),
            target: backend.public_id(),
            direction: direction.as_str().to_string(),
            transfer_id: transfer_id.to_string(),
            state: state.as_str().to_string(),
            amount: ticket.amount,
            asset,
        };
        Ok(wallet_transfer_result(
            ticket.user_id,
            client_ref.to_string(),
            from,
            to,
            vec![leg],
            String::new(),
            false,
        ))
    }

    async fn single_delivery_transfer(
        &self,
        ticket: &WalletTransferTicket,
        backend: &EngineBackend,
        from: TransferAccount,
        to: TransferAccount,
        client_ref: &str,
    ) -> Result<WalletTransferResult, ApiError> {
        let delivery = backend
            .delivery
            .as_ref()
            .ok_or_else(|| ApiError::bad_request("delivery ledger is not configured"))?;
        let direction = if from == TransferAccount::Spot {
            BridgeDirection::Deposit
        } else {
            BridgeDirection::Withdraw
        };
        let transfer_id = wallet_transfer_id(ticket.user_id, &backend.id, client_ref);
        let transfer = delivery
            .begin_transfer(transfer_id, ticket.user_id, ticket.amount, direction)
            .await?;
        let leg = WalletTransferLeg {
            account: TransferAccount::Delivery.as_str().to_string(),
            target: backend.public_id(),
            direction: direction.as_str().to_string(),
            transfer_id: transfer.transfer_id.to_string(),
            state: transfer.state.as_str().to_string(),
            amount: ticket.amount,
            asset: transfer.asset,
        };
        Ok(wallet_transfer_result(
            ticket.user_id,
            client_ref.to_string(),
            from,
            to,
            vec![leg],
            String::new(),
            false,
        ))
    }

    /// Route perp<->options through spot: source -> spot escrow -> spot user,
    /// then spot user -> spot escrow -> destination. Both legs are durable and
    /// idempotent, so a retry with the same client id resumes the route.
    async fn hub_transfer(
        &self,
        ticket: &WalletTransferTicket,
        perp_backend: &EngineBackend,
        options_backend: &EngineBackend,
        from: TransferAccount,
        to: TransferAccount,
        client_ref: &str,
    ) -> Result<WalletTransferResult, ApiError> {
        let perp = perp_backend
            .perp
            .as_ref()
            .ok_or_else(|| ApiError::bad_request("perp ledger is not configured"))?;
        let options = options_backend
            .options
            .as_ref()
            .ok_or_else(|| ApiError::bad_request("options ledger is not configured"))?;
        let instrument = perp
            .instrument()
            .await?
            .ok_or_else(|| ApiError::bad_request("perp instrument is not configured"))?;
        let contract = options.contract().await?;
        if instrument.quote_asset != contract.settlement_asset {
            let perp_code = perp_backend.quote_code().await?;
            let options_code = options_backend.quote_code().await?;
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "transfer_asset_mismatch",
                format!(
                    "perp collateral is {perp_code} but options collateral is {options_code}; transfer through spot or convert the asset first"
                ),
            ));
        }
        let asset = instrument.quote_asset;
        let mut legs = Vec::with_capacity(2);

        let source_ref = format!("{client_ref}:spot-hub-out");
        let (source_leg, source_state) = if from == TransferAccount::Perp {
            let transfer_id = wallet_transfer_id(ticket.user_id, &perp_backend.id, &source_ref);
            let transfer = perp
                .begin_transfer(
                    transfer_id,
                    ticket.user_id,
                    ticket.amount,
                    BridgeDirection::Withdraw,
                )
                .await?;
            let leg = WalletTransferLeg {
                account: TransferAccount::Perp.as_str().to_string(),
                target: perp_backend.public_id(),
                direction: BridgeDirection::Withdraw.as_str().to_string(),
                transfer_id: transfer.transfer_id.to_string(),
                state: transfer.state.as_str().to_string(),
                amount: ticket.amount,
                asset,
            };
            let state = wait_for_perp_state(perp, transfer_id, leg.state.clone()).await?;
            (leg, state)
        } else {
            let (transfer_id, state, asset) = options
                .begin_collateral_transfer(
                    ticket.user_id,
                    ticket.amount,
                    OptionBridgeDirection::Withdraw,
                    &source_ref,
                )
                .await?;
            let leg = WalletTransferLeg {
                account: TransferAccount::Options.as_str().to_string(),
                target: options_backend.public_id(),
                direction: OptionBridgeDirection::Withdraw.as_str().to_string(),
                transfer_id: transfer_id.to_string(),
                state: state.as_str().to_string(),
                amount: ticket.amount,
                asset,
            };
            let state = wait_for_options_state(options, transfer_id, leg.state.clone()).await?;
            (leg, state)
        };
        legs.push(source_leg);
        if source_state == "failed" {
            return Ok(wallet_transfer_result(
                ticket.user_id,
                client_ref.to_string(),
                from,
                to,
                legs,
                "the source leg failed; no destination leg was created".to_string(),
                false,
            ));
        }
        if source_state != "complete" {
            return Ok(wallet_transfer_result(
                ticket.user_id,
                client_ref.to_string(),
                from,
                to,
                legs,
                "the source leg is still settling; retry with the same client_transfer_id to continue through spot".to_string(),
                true,
            ));
        }

        let destination_ref = format!("{client_ref}:spot-hub-in");
        let destination_leg = if to == TransferAccount::Options {
            let (transfer_id, state, asset) = options
                .begin_collateral_transfer(
                    ticket.user_id,
                    ticket.amount,
                    OptionBridgeDirection::Deposit,
                    &destination_ref,
                )
                .await?;
            WalletTransferLeg {
                account: TransferAccount::Options.as_str().to_string(),
                target: options_backend.public_id(),
                direction: OptionBridgeDirection::Deposit.as_str().to_string(),
                transfer_id: transfer_id.to_string(),
                state: state.as_str().to_string(),
                amount: ticket.amount,
                asset,
            }
        } else {
            let transfer_id =
                wallet_transfer_id(ticket.user_id, &perp_backend.id, &destination_ref);
            let transfer = perp
                .begin_transfer(
                    transfer_id,
                    ticket.user_id,
                    ticket.amount,
                    BridgeDirection::Deposit,
                )
                .await?;
            WalletTransferLeg {
                account: TransferAccount::Perp.as_str().to_string(),
                target: perp_backend.public_id(),
                direction: BridgeDirection::Deposit.as_str().to_string(),
                transfer_id: transfer.transfer_id.to_string(),
                state: transfer.state.as_str().to_string(),
                amount: ticket.amount,
                asset: transfer.asset,
            }
        };
        legs.push(destination_leg);
        Ok(wallet_transfer_result(
            ticket.user_id,
            client_ref.to_string(),
            from,
            to,
            legs,
            String::new(),
            false,
        ))
    }

    pub async fn place_conditional(
        &self,
        ticket: ConditionalTicket,
    ) -> Result<PerpConditionalOutcome, ApiError> {
        self.backend(&ticket.target)?
            .place_perp_conditional(ticket)
            .await
    }

    pub async fn perp_conditional(
        &self,
        target: &str,
        order_id: u128,
    ) -> Result<Option<ConditionalOrderView>, ApiError> {
        let backend = self.backend(target)?;
        if let Some(perp) = backend.perp.as_ref() {
            return perp.conditional(order_id).await;
        }
        if let Some(delivery) = backend.delivery.as_ref() {
            return delivery.conditional(order_id).await;
        }
        Err(ApiError::bad_request(
            "perpetual or delivery target required",
        ))
    }

    pub async fn perp_conditionals(
        &self,
        target: &str,
        user_id: u64,
        limit: usize,
    ) -> Result<Vec<ConditionalOrderView>, ApiError> {
        let backend = self.backend(target)?;
        if let Some(perp) = backend.perp.as_ref() {
            return perp.conditionals(user_id, limit).await;
        }
        if let Some(delivery) = backend.delivery.as_ref() {
            return delivery.conditionals(user_id, limit).await;
        }
        Err(ApiError::bad_request(
            "perpetual or delivery target required",
        ))
    }

    pub async fn cancel_perp_conditional(
        &self,
        target: &str,
        user_id: u64,
        order_id: u128,
    ) -> Result<ConditionalOrderView, ApiError> {
        let backend = self.backend(target)?;
        if let Some(perp) = backend.perp.as_ref() {
            let conditional = perp.conditional(order_id).await?.ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "conditional_not_found",
                    "perp conditional is not known to the ledger",
                )
            })?;
            if conditional.user != user_id {
                return Err(ApiError::conflict(
                    "not_conditional_owner",
                    "the conditional belongs to another user",
                ));
            }
            perp.cancel_conditional(order_id).await?;
            backend.invalidate_caches().await;
            return perp.conditional(order_id).await?.ok_or_else(|| {
                ApiError::decode("perp conditional disappeared after cancellation")
            });
        }
        if let Some(delivery) = backend.delivery.as_ref() {
            let conditional = delivery.conditional(order_id).await?.ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "conditional_not_found",
                    "delivery conditional is not known to the ledger",
                )
            })?;
            if conditional.user != user_id {
                return Err(ApiError::conflict(
                    "not_conditional_owner",
                    "the conditional belongs to another user",
                ));
            }
            delivery.cancel_conditional(order_id).await?;
            backend.invalidate_caches().await;
            return delivery.conditional(order_id).await?.ok_or_else(|| {
                ApiError::decode("delivery conditional disappeared after cancellation")
            });
        }
        Err(ApiError::bad_request(
            "perpetual or delivery target required",
        ))
    }

    /// User-scoped perpetual/delivery account snapshot: account, positions,
    /// mark, instrument/account risk, TP/SL conditionals and bridge transfers.
    /// Unlike the legacy combined demo state view it exposes no node, engine
    /// book, event retention or target-catalog internals.
    pub async fn perp_account(
        &self,
        target: &str,
        user_id: u64,
    ) -> Result<PerpStateView, ApiError> {
        let backend = self.backend(target)?;
        backend
            .perp_view(user_id)
            .await?
            .ok_or_else(|| ApiError::bad_request("perpetual or delivery target required"))
    }

    /// Current positions for one user on the selected perpetual or delivery
    /// target.
    pub async fn perp_positions(
        &self,
        target: &str,
        user_id: u64,
    ) -> Result<Vec<matchengine_perp_ledger::types::PositionView>, ApiError> {
        let backend = self.backend(target)?;
        if let Some(perp) = backend.perp.as_ref() {
            return perp.positions(user_id).await;
        }
        if let Some(delivery) = backend.delivery.as_ref() {
            return delivery.positions(user_id).await;
        }
        Err(ApiError::bad_request(
            "perp positions require a perpetual or delivery target",
        ))
    }

    /// Recent collateral transfers for one user across the perp and options
    /// ledgers, newest first. Both products share the spot escrow, so the
    /// unified wallet shows one history instead of one list per target.
    pub async fn wallet_transfers(
        &self,
        _target: &str,
        user_id: u64,
        limit: usize,
    ) -> Result<Vec<WalletTransferRow>, ApiError> {
        let mut rows = Vec::new();
        if let Some(backend) = self
            .targets()
            .iter()
            .find(|backend| backend.product == Product::Perpetual && backend.perp.is_some())
            && let Some(perp) = backend.perp.as_ref()
        {
            for view in perp.transfers(user_id, 256).await? {
                let (from, to) = match view.direction {
                    BridgeDirection::Deposit => ("spot", "perp"),
                    BridgeDirection::Withdraw => ("perp", "spot"),
                };
                rows.push(WalletTransferRow {
                    transfer_id: view.transfer_id,
                    user: view.user,
                    asset: view.asset,
                    amount: view.amount,
                    direction: view.direction.as_str().to_string(),
                    state: view.state.as_str().to_string(),
                    reason: view.reason,
                    created_ms: view.created_ms,
                    updated_ms: view.updated_ms,
                    updated_seq: view.updated_seq,
                    account: TransferAccount::Perp.as_str().to_string(),
                    target: backend.public_id(),
                    from: from.to_string(),
                    to: to.to_string(),
                });
            }
        }
        if let Some(backend) = self
            .targets()
            .iter()
            .find(|backend| backend.product == Product::Delivery && backend.delivery.is_some())
            && let Some(delivery) = backend.delivery.as_ref()
        {
            for view in delivery.transfer_views_native(user_id, 256).await? {
                let (from, to) = match view.direction {
                    matchengine_delivery_ledger::types::BridgeDirection::Deposit => {
                        ("spot", "delivery")
                    }
                    matchengine_delivery_ledger::types::BridgeDirection::Withdraw => {
                        ("delivery", "spot")
                    }
                };
                rows.push(WalletTransferRow {
                    transfer_id: view.transfer_id,
                    user: view.user,
                    asset: view.asset,
                    amount: view.amount,
                    direction: view.direction.as_str().to_string(),
                    state: view.state.as_str().to_string(),
                    reason: view.reason,
                    created_ms: view.created_ms,
                    updated_ms: view.updated_ms,
                    updated_seq: view.updated_seq,
                    account: TransferAccount::Delivery.as_str().to_string(),
                    target: backend.public_id(),
                    from: from.to_string(),
                    to: to.to_string(),
                });
            }
        }
        if let Some(backend) = self
            .targets()
            .iter()
            .find(|backend| backend.product == Product::Options && backend.options.is_some())
            && let Some(options) = backend.options.as_ref()
        {
            for view in options.user_state(user_id).await?.transfers {
                let (from, to) = if view.direction == "withdraw" {
                    ("options", "spot")
                } else {
                    ("spot", "options")
                };
                rows.push(WalletTransferRow {
                    transfer_id: view.transfer_id,
                    user: view.user,
                    asset: view.asset,
                    amount: view.amount,
                    direction: view.direction,
                    state: view.state,
                    reason: view.reason,
                    created_ms: view.created_ms,
                    updated_ms: view.updated_ms,
                    updated_seq: view.updated_seq,
                    account: TransferAccount::Options.as_str().to_string(),
                    target: backend.public_id(),
                    from: from.to_string(),
                    to: to.to_string(),
                });
            }
        }
        rows.sort_by(|left, right| {
            right
                .created_ms
                .cmp(&left.created_ms)
                .then(right.updated_seq.cmp(&left.updated_seq))
        });
        rows.truncate(limit.clamp(1, 256));
        Ok(rows)
    }

    /// Asset snapshot for one backend, enriching a spot wallet with the
    /// shared ledger's other asset codes (for example bridge USDT/USD).
    async fn wallet_assets(
        &self,
        backend: &Arc<EngineBackend>,
        user_id: u64,
    ) -> Result<AssetsState, ApiError> {
        let mut state = backend.assets(user_id).await?;
        if !state.ledger || backend.product != Product::Spot {
            return Ok(state);
        }
        let current: Vec<String> = state
            .balances
            .iter()
            .map(|balance| balance.asset.clone())
            .collect();
        let codes = spot_wallet_asset_codes(&self.targets(), &current);
        let extra: Vec<String> = codes
            .into_iter()
            .filter(|code| {
                !state
                    .balances
                    .iter()
                    .any(|balance| balance.asset.eq_ignore_ascii_case(code))
            })
            .collect();
        if !extra.is_empty() {
            let balances = backend
                .ledger_asset_balances(user_id, &extra)
                .await
                .unwrap_or_default();
            for balance in balances {
                if !state
                    .balances
                    .iter()
                    .any(|existing| existing.asset.eq_ignore_ascii_case(&balance.asset))
                {
                    state.balances.push(balance);
                }
            }
            state
                .balances
                .sort_by(|left, right| left.asset.cmp(&right.asset));
        }
        Ok(state)
    }

    pub async fn assets(&self, target: &str, user_id: u64) -> Result<AssetsState, ApiError> {
        let backend = self.backend(target)?;
        let mut state = self.wallet_assets(&backend, user_id).await?;
        if state.ledger {
            if backend.product == Product::Perpetual || backend.product == Product::Delivery {
                // The derivative wallet bridge deposits from the shared spot
                // escrow. Carry those balances on the same pushed asset frame
                // so the terminal does not poll the spot target every 5 s.
                let targets = self.targets();
                if let Some(spot) = targets
                    .into_iter()
                    .find(|candidate| candidate.product == Product::Spot)
                    && let Ok(spot_state) = self.wallet_assets(&spot, user_id).await
                    && spot_state.ledger
                {
                    state.spot_balances = Some(spot_state.balances);
                }
            }
            return Ok(state);
        }
        // Binance shows the account wallet on every pair. When the selected
        // target is not ledger-enforced, use the first enforced target's
        // ledger client for both the selected pair (for example GBP/USD) and
        // the wallet pair (for example BTC/USDT). `enforced` stays false so the
        // ticket still reports that this symbol does not reserve funds.
        let targets = self.targets();
        let Some(wallet) = targets.iter().find(|candidate| candidate.ledger.is_some()) else {
            return Ok(state);
        };
        let wallet_state = wallet.assets(user_id).await?;
        if !wallet_state.ledger {
            return Ok(state);
        }
        let selected_balances = match tokio::time::timeout(
            Duration::from_secs(1),
            backend.symbol_config_cached(),
        )
        .await
        {
            Ok(Ok(symbol)) => wallet
                .ledger_balances(user_id, &symbol)
                .await
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let mut balances = selected_balances;
        for balance in wallet_state.balances {
            if !balances
                .iter()
                .any(|existing| existing.asset == balance.asset)
            {
                balances.push(balance);
            }
        }
        state.ledger = true;
        state.source_target = wallet_state.source_target;
        state.balances = balances;
        Ok(state)
    }

    pub async fn events_with_wait(
        &self,
        target: &str,
        after: Option<EventId>,
        limit: usize,
        wait_ms: u64,
    ) -> Result<EventsPage, ApiError> {
        self.backend(target)?
            .events_with_wait(after, limit, wait_ms)
            .await
    }

    pub async fn events_json_with_wait(
        &self,
        target: &str,
        after: Option<EventId>,
        limit: usize,
        wait_ms: u64,
    ) -> Result<Bytes, ApiError> {
        self.backend(target)?
            .events_json_with_wait(after, limit, wait_ms)
            .await
    }

    pub async fn place(&self, ticket: PlaceTicket) -> Result<PlaceOutcome, ApiError> {
        let started = std::time::Instant::now();
        let result = match self.backend(&ticket.target) {
            Ok(backend) => {
                let result = backend.place(ticket).await;
                self.invalidate_target_read_caches(backend.as_ref());
                result
            }
            Err(error) => Err(error),
        };
        self.latency.record(Hop::BffTotal, started.elapsed());
        result
    }

    pub async fn place_batch(
        &self,
        request: PlaceBatchTicket,
    ) -> Result<PlaceBatchOutcome, ApiError> {
        let started = std::time::Instant::now();
        let target = request
            .orders
            .iter()
            .map(|ticket| ticket.target.as_str())
            .find(|target| !target.is_empty())
            .unwrap_or("");
        if request
            .orders
            .iter()
            .any(|ticket| !ticket.target.is_empty() && ticket.target != target)
        {
            return Err(ApiError::bad_request(
                "every order in a batch must name the same target",
            ));
        }
        let result = match self.backend(target) {
            Ok(backend) => {
                let result = backend.place_batch(request.orders).await;
                self.invalidate_target_read_caches(backend.as_ref());
                result
            }
            Err(error) => Err(error),
        };
        self.latency.record(Hop::BffTotal, started.elapsed());
        result
    }

    pub async fn order_status(
        &self,
        target: &str,
        intent_id: u128,
    ) -> Result<OrderStatusResponse, ApiError> {
        self.backend(target)?.order_status(intent_id).await
    }

    pub async fn preview_freeze(&self, ticket: PlaceTicket) -> Result<FreezePreview, ApiError> {
        self.backend(&ticket.target)?.preview_freeze(ticket).await
    }

    pub async fn cancel(&self, request: CancelTicket) -> Result<OrderResult, ApiError> {
        let backend = self.backend(&request.target)?;
        let result = backend.cancel(request).await;
        self.invalidate_target_read_caches(backend.as_ref());
        result
    }

    pub async fn cancel_batch(
        &self,
        request: BatchCancelTicket,
    ) -> Result<BatchCancelOutcome, ApiError> {
        let target = request
            .orders
            .iter()
            .map(|order| order.target.as_str())
            .find(|target| !target.is_empty())
            .unwrap_or("")
            .to_string();
        if request
            .orders
            .iter()
            .any(|order| !order.target.is_empty() && order.target != target)
        {
            return Err(ApiError::bad_request(
                "every order in a batch must name the same target",
            ));
        }
        let backend = self.backend(&target)?;
        let results = backend.cancel_batch(request.orders).await;
        self.invalidate_target_read_caches(backend.as_ref());
        let results = results?;
        Ok(BatchCancelOutcome {
            schema_version: SCHEMA_VERSION,
            target,
            results,
        })
    }

    pub async fn amend(&self, request: AmendTicket) -> Result<OrderResult, ApiError> {
        let backend = self.backend(&request.target)?;
        let result = backend.amend(request).await;
        self.invalidate_target_read_caches(backend.as_ref());
        result
    }

    pub async fn configure_symbol(
        &self,
        target: &str,
        config: SymbolConfig,
    ) -> Result<OrderResult, ApiError> {
        let backend = self.backend(target)?;
        let result = backend.configure_symbol(config).await;
        self.invalidate_target_read_caches(backend.as_ref());
        result
    }
}

/// Prefix one failed item with its zero-based batch position, matching the
/// spot batch placement error contract.
fn batch_item_error(index: usize, mut error: ApiError) -> ApiError {
    error.message = format!("batch item {index}: {}", error.message);
    error
}

/// Cancel dedupe key must include the order identity the caller believes it is
/// cancelling. A stale price/side (for example after an amend) must not poison
/// every later retry through `cancel:<sequence>`: the engine would replay the
/// first rejection forever.
fn engine_order_side(side: matchengine_ledger::types::OrderSide) -> OrderSide {
    match side {
        matchengine_ledger::types::OrderSide::Buy => OrderSide::Buy,
        matchengine_ledger::types::OrderSide::Sell => OrderSide::Sell,
    }
}

fn cancel_request_id(order: &Order, ledger_intent: Option<u128>) -> String {
    let side = match order.side {
        OrderSide::Buy => "buy",
        OrderSide::Sell => "sell",
    };
    match ledger_intent {
        Some(order_id) => format!(
            "cancel:{order_id}:{side}:{}:{}",
            order.price.raw(),
            order.sequence
        ),
        None => format!("cancel:{side}:{}:{}", order.price.raw(), order.sequence),
    }
}

/// Amend dedupe key includes the order identity the caller is amending
/// (`side`, current price, sequence) plus the requested terms. A retry after a
/// stale-price rejection must not reuse the rejected key; an identical retry
/// still dedupes.
fn amend_request_id(
    order: &Order,
    ledger_intent: Option<u128>,
    new_price: Option<Fixed>,
    new_volume: Option<Fixed>,
) -> String {
    let mut hasher = blake3::Hasher::new();
    let side: &[u8] = match order.side {
        OrderSide::Buy => b"buy",
        OrderSide::Sell => b"sell",
    };
    hasher.update(side);
    hasher.update(&order.price.raw().to_le_bytes());
    hasher.update(&order.sequence.to_le_bytes());
    if let Some(order_id) = ledger_intent {
        hasher.update(&order_id.to_le_bytes());
    }
    if let Some(price) = new_price {
        hasher.update(&price.raw().to_le_bytes());
    }
    if let Some(volume) = new_volume {
        hasher.update(&volume.raw().to_le_bytes());
    }
    format!("amend:{}:{}", order.sequence, hasher.finalize().to_hex())
}

/// Returns the terminal kind when the placed sequence was cancelled or expired
/// without any fill. Such an intent must be finished directly: binding it races
/// the ingestor, which ignores terminal events for a sequence that is not bound
/// yet and would leave the order open forever.
fn terminal_without_fill(events: &[MatchEvent], sequence: u64) -> Option<MatchEventKind> {
    let mut terminal = None;
    let mut filled = false;
    for event in events {
        if event.order_sequence != sequence {
            continue;
        }
        match event.kind {
            MatchEventKind::Fill => filled = true,
            MatchEventKind::Cancelled | MatchEventKind::Expired => terminal = Some(event.kind),
            _ => {}
        }
    }
    if filled { None } else { terminal }
}

/// Follows the `Amended` events for the order the caller amended and returns
/// its final identity. `OrderResult.sequence` is the sequence consumed by the
/// amend request, not the resting order's identity: a same-price reduction
/// keeps the old sequence, while a move re-inserts under a new one.
fn amended_sequence(result: &OrderResult, old_sequence: u64) -> Option<u64> {
    let mut current = old_sequence;
    let mut found = false;
    for event in &result.events {
        if event.kind != MatchEventKind::Amended {
            continue;
        }
        if event.previous_sequence == Some(current) || event.order_sequence == current {
            current = event.order_sequence;
            found = true;
        }
    }
    found.then_some(current)
}

fn is_definite_rejection(error: &ApiError) -> bool {
    matches!(
        error.status,
        StatusCode::BAD_REQUEST
            | StatusCode::CONFLICT
            | StatusCode::NOT_FOUND
            | StatusCode::UNPROCESSABLE_ENTITY
    )
}

/// Validate delivery target configuration invariants. Delivery targets need a
/// delivery ledger endpoint and positive contract id, and must not mix spot,
/// perp or options fields; non-delivery targets must not carry delivery fields.
pub(crate) fn validate_delivery_target(target: &TargetSpec) -> Result<(), String> {
    if target.product == Product::Delivery {
        if target
            .delivery_ledger_addr
            .as_deref()
            .is_none_or(|addr| addr.trim().is_empty())
        {
            return Err(format!(
                "delivery target {} needs a non-empty deliveryLedgerAddr",
                target.id
            ));
        }
        if target.delivery_contract.unwrap_or(0) == 0 {
            return Err(format!(
                "delivery target {} needs a positive deliveryContract",
                target.id
            ));
        }
        if target
            .delivery_mark_addr
            .as_deref()
            .is_some_and(|addr| addr.trim().is_empty())
        {
            return Err(format!(
                "target {} has an empty deliveryMarkAddr",
                target.id
            ));
        }
        for shard in &target.delivery_ledger_shards {
            if shard.addr.trim().is_empty() {
                return Err(format!(
                    "target {} has an empty deliveryLedgerShards addr",
                    target.id
                ));
            }
            if shard.to_user.is_some_and(|end| end <= shard.from_user) {
                return Err(format!(
                    "target {} has an empty deliveryLedgerShards range",
                    target.id
                ));
            }
        }
        if target.ledger_addr.is_some()
            || target.ledger_target.is_some()
            || !target.ledger_shards.is_empty()
            || target.perp_ledger_addr.is_some()
            || !target.perp_ledger_shards.is_empty()
            || target.perp_instrument.is_some()
            || target.perp_target.is_some()
            || target.perp_mark_addr.is_some()
            || target.options_ledger_addr.is_some()
            || target.options_contract.is_some()
            || target.options_target.is_some()
            || target.options_pricer_addr.is_some()
            || target.options_underlying.is_some()
            || target.options_expiry_ts.is_some()
            || target.options_strike.is_some()
            || target.options_right.is_some()
            || target.options_multiplier.is_some()
            || target.options_last_trade_ts.is_some()
            || target.options_settlement_ts.is_some()
            || target.options_cutoff_time.is_some()
            || target.market_data_addr.is_some()
            || target.market_data_symbol.is_some()
        {
            return Err(format!(
                "delivery target {} must not set spot, perp or options fields",
                target.id
            ));
        }
        return Ok(());
    }
    if target.delivery_ledger_addr.is_some()
        || !target.delivery_ledger_shards.is_empty()
        || target.delivery_contract.is_some()
        || target.delivery_target.is_some()
        || target.delivery_mark_addr.is_some()
        || target.delivery_expiry_ts.is_some()
        || target.delivery_last_trade_ts.is_some()
        || target.delivery_settlement_ts.is_some()
        || target.delivery_contract_type.is_some()
        || target.delivery_display_alias.is_some()
        || target.delivery_multiplier.is_some()
    {
        return Err(format!(
            "target {} sets delivery fields on a non-delivery target",
            target.id
        ));
    }
    Ok(())
}

fn validate_product(
    symbol: &SymbolConfig,
    product: Product,
    leverage: u32,
) -> Result<(), ApiError> {
    if product == Product::Delivery {
        if leverage == 0 {
            return Err(ApiError::bad_request("leverage must be positive"));
        }
        return Ok(());
    }
    if product != Product::Perpetual {
        return Ok(());
    }
    validate_leverage(leverage).map_err(ApiError::bad_request)?;
    if !perpetual_supported(symbol) {
        return Err(ApiError::bad_request(PERPETUAL_POLICY_HINT));
    }
    Ok(())
}

fn estimated_freezes(items: &[DeskOrder]) -> impl Iterator<Item = &FreezeEstimate> {
    items
        .iter()
        .filter_map(|entry| entry.economics.as_ref().map(|economics| &economics.freeze))
}

fn freeze_state(orders: &[DeskOrder], stops: &[DeskOrder]) -> FreezeState {
    let total_orders = orders.len() + stops.len();
    let estimated = orders
        .iter()
        .chain(stops.iter())
        .filter(|entry| entry.economics.is_some())
        .count();
    FreezeState {
        orders: summarize_freezes(estimated_freezes(orders)),
        stops: summarize_freezes(estimated_freezes(stops)),
        total: summarize_freezes(estimated_freezes(orders).chain(estimated_freezes(stops))),
        estimated,
        unestimated: total_orders - estimated,
    }
}

/// Mirrors `OrderBook::depth`. `/read orderbook_orders` returns the stored
/// resting orders, whose `volume` is already the *visible* tranche: `rest()`
/// moves any iceberg reserve into `hidden_volume`. Summing `volume` here is
/// therefore the visible depth and must not subtract `hidden_volume` again.
#[cfg(test)]
fn depth_from_orders(orders: &[Order], side: OrderSide, levels: usize) -> Vec<DepthLevel> {
    if levels == 0 {
        return Vec::new();
    }
    let mut side_orders: Vec<&Order> = orders.iter().filter(|order| order.side == side).collect();
    match side {
        OrderSide::Buy => {
            side_orders.sort_by(|a, b| b.price.cmp(&a.price).then(a.sequence.cmp(&b.sequence)))
        }
        OrderSide::Sell => {
            side_orders.sort_by(|a, b| a.price.cmp(&b.price).then(a.sequence.cmp(&b.sequence)))
        }
    }

    let mut depth: Vec<DepthLevel> = Vec::new();
    for order in side_orders {
        if let Some(level) = depth.last_mut()
            && level.price == order.price
        {
            level.volume += order.volume;
            level.orders += 1;
            continue;
        }
        if depth.len() >= levels {
            break;
        }
        depth.push(DepthLevel {
            price: order.price,
            volume: order.volume,
            orders: 1,
        });
    }
    depth
}

/// Filter and bound one cached full-book side for a user/depth view.
fn page_from_book(
    orders: &[Order],
    stops: &[Order],
    book: StateBook,
    owner: Option<u64>,
) -> OrderPage {
    let source = match book {
        StateBook::Orders => orders,
        StateBook::Stops => stops,
    };
    let mut rows: Vec<Order> = source
        .iter()
        .copied()
        .filter(|order| owner.is_none_or(|owner| order.owner_id == Some(owner)))
        .collect();
    rows.sort_by_key(|a| std::cmp::Reverse(a.sequence));
    let total = rows.len() as u64;
    let has_more = rows.len() > MAX_STATE_ORDERS;
    rows.truncate(MAX_STATE_ORDERS);
    let next_before = rows.last().map(|order| order.sequence);
    OrderPage {
        orders: rows,
        next_before,
        has_more,
        total,
    }
}

#[derive(Debug, Clone, Copy)]
enum WriteKind {
    Place { volume: Fixed },
    Cancel,
    Amend,
    Other,
}

fn write_kind(request: &MatchEngineRequest) -> WriteKind {
    match request {
        MatchEngineRequest::Place { order, .. } => WriteKind::Place {
            volume: order.volume,
        },
        MatchEngineRequest::Cancel { .. } => WriteKind::Cancel,
        MatchEngineRequest::Amend { .. } => WriteKind::Amend,
        _ => WriteKind::Other,
    }
}

/// Derives the explicit lifecycle status from one engine response. Never
/// reports REJECTED for a committed request that produced no rejection event.
fn engine_response_status(kind: WriteKind, response: &MatchEngineResponse) -> String {
    if response.error.is_some()
        || response
            .events
            .iter()
            .any(|event| event.kind == MatchEventKind::Rejected)
    {
        return "REJECTED".to_string();
    }
    match kind {
        WriteKind::Place { volume } => {
            let sequence = response.sequence;
            let mut filled = Fixed::ZERO;
            let mut terminal = None;
            for event in &response.events {
                if sequence.is_some_and(|sequence| event.order_sequence != sequence) {
                    continue;
                }
                match event.kind {
                    MatchEventKind::Fill => {
                        filled = filled.saturating_add(event.volume);
                    }
                    MatchEventKind::Cancelled => terminal = Some("CANCELED"),
                    MatchEventKind::Expired => terminal = Some("EXPIRED"),
                    _ => {}
                }
            }
            if let Some(terminal) = terminal {
                return terminal.to_string();
            }
            if volume > Fixed::ZERO && filled >= volume {
                "FILLED".to_string()
            } else if filled > Fixed::ZERO {
                "PARTIALLY_FILLED".to_string()
            } else {
                "NEW".to_string()
            }
        }
        WriteKind::Cancel => {
            if response
                .events
                .iter()
                .any(|event| event.kind == MatchEventKind::Cancelled)
            {
                "CANCELED".to_string()
            } else if response
                .events
                .iter()
                .any(|event| event.kind == MatchEventKind::Expired)
            {
                "EXPIRED".to_string()
            } else {
                "NEW".to_string()
            }
        }
        WriteKind::Amend | WriteKind::Other => "NEW".to_string(),
    }
}

fn order_result(
    response: EngineWriteResult,
    target: &str,
    product: Product,
    status: String,
) -> OrderResult {
    OrderResult {
        schema_version: SCHEMA_VERSION,
        target: target.to_string(),
        product,
        sequence: response.response.sequence,
        log_index: response.log_index,
        events: response.response.events.to_vec(),
        events_truncated: response.response.events_truncated,
        error: response.response.error,
        intent_id: None,
        state: None,
        status,
        client_order_id: None,
        price: None,
        orig_qty: None,
        executed_qty: None,
    }
}

/// A stable error envelope for the demo API.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub kind: &'static str,
    pub message: String,
    pub leader_id: Option<u64>,
    pub leader_addr: Option<String>,
}

impl ApiError {
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "bad_request", message)
    }

    pub fn conflict(kind: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, kind, message)
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "unavailable", message)
    }

    pub fn not_configured(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "not_configured", message)
    }

    pub fn decode(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, "decode", message)
    }

    pub(crate) fn new(status: StatusCode, kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            kind,
            message: message.into(),
            leader_id: None,
            leader_addr: None,
        }
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}

impl std::error::Error for ApiError {}

fn parse_tif(tif: &str, expiry_ms: Option<u64>) -> Result<TimeInForce, ApiError> {
    match tif.to_ascii_uppercase().as_str() {
        "" | "GTC" => Ok(TimeInForce::Gtc),
        "IOC" => Ok(TimeInForce::Ioc),
        "FOK" => Ok(TimeInForce::Fok),
        "DAY" => Ok(TimeInForce::Day),
        "GTD" => {
            let expiry =
                expiry_ms.ok_or_else(|| ApiError::bad_request("GTD requires expiry_ms"))?;
            if expiry == 0 {
                return Err(ApiError::bad_request(
                    "GTD expiry_ms must be greater than 0",
                ));
            }
            Ok(TimeInForce::Gtd(expiry))
        }
        other => Err(ApiError::bad_request(format!(
            "unsupported time in force: {other}"
        ))),
    }
}

fn validate_fee_rate(rate: Fixed, field: &str) -> Result<Fixed, ApiError> {
    if !(MIN_FEE_RATE..=MAX_FEE_RATE).contains(&rate) {
        return Err(ApiError::bad_request(format!(
            "{field} must be between -1 and 1 (0.001 = 10 bps)"
        )));
    }
    Ok(rate)
}

/// Engine-owned portion of one product's state; `DemoApp` adds the backend
/// metadata shared by both products.
#[derive(Clone)]
struct EngineState {
    node: NodeState,
    symbol: SymbolState,
    book: BookState,
    orders: OrdersState,
    stops: OrdersState,
    freeze: FreezeState,
    events: EventsState,
    market_data: MarketDataState,
}

impl EngineState {
    /// Returns a copy containing only the requested user's orders and stops,
    /// with the freeze estimate recomputed for that subset and the display cap
    /// applied. `None` keeps the legacy all-user desk view.
    #[cfg(test)]
    fn for_user(mut self, user_id: Option<u64>) -> Self {
        if let Some(owner) = user_id {
            self.orders
                .items
                .retain(|entry| entry.order.owner_id == Some(owner));
            self.stops
                .items
                .retain(|entry| entry.order.owner_id == Some(owner));
            self.freeze = freeze_state(&self.orders.items, &self.stops.items);
        }
        // Show the newest sequences first. An amend that changes price or
        // increases volume re-inserts the order under a new sequence, so a
        // first-200-by-ascending-sequence window would hide the amended order
        // even though the write succeeded.
        self.orders
            .items
            .sort_by_key(|entry| std::cmp::Reverse(entry.order.sequence));
        self.stops
            .items
            .sort_by_key(|entry| std::cmp::Reverse(entry.order.sequence));
        self.orders.total = self.orders.items.len();
        self.orders.truncated = self.orders.total > MAX_STATE_ORDERS;
        self.orders.items.truncate(MAX_STATE_ORDERS);
        self.stops.total = self.stops.items.len();
        self.stops.truncated = self.stops.total > MAX_STATE_ORDERS;
        self.stops.items.truncate(MAX_STATE_ORDERS);
        self
    }
}

/// Keys in `BackendInfo` that describe internal topology/order routing.
const INTERNAL_BACKEND_KEYS: &[&str] = &[
    "http_addr",
    "engine_id",
    "ledger_target",
    "perp_ledger",
    "perp_instrument",
    "perp_target",
    "delivery_target",
    "options_target",
    "order_entry",
    "order_wait_ms",
];

fn strip_internal_backend_fields(value: &mut Value) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    for key in ["spot", "perpetual", "options", "delivery"] {
        if let Some(entry) = object.get_mut(key).and_then(Value::as_object_mut) {
            for internal in INTERNAL_BACKEND_KEYS {
                entry.remove(*internal);
            }
        }
    }
    if let Some(targets) = object.get_mut("targets").and_then(Value::as_array_mut) {
        for target in targets {
            if let Some(entry) = target.as_object_mut() {
                for internal in INTERNAL_BACKEND_KEYS {
                    entry.remove(*internal);
                }
            }
        }
    }
}

#[derive(Serialize)]
pub struct StateResponse {
    pub schema_version: u8,
    pub target: String,
    /// Internal target id; `target` stays the public symbol alias.
    #[serde(rename = "targetId")]
    pub target_id: String,
    pub product: Product,
    pub backend: BackendInfo,
    /// Omitted when the caller sends `include_backends=false`; the terminal
    /// reads the catalog from `/demo/api/backends` instead of every poll.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backends: Option<BackendsState>,
    pub node: NodeState,
    pub symbol: SymbolState,
    pub book: BookState,
    pub orders: OrdersState,
    pub stops: OrdersState,
    pub freeze: FreezeState,
    pub events: EventsState,
    pub market_data: MarketDataState,
    /// Monotonic snapshot cursor (engine event log id). Clients drop a state
    /// response whose cursor is older than the latest private execution report.
    #[serde(default)]
    pub state_version: Option<EventId>,
    /// Applied ledger sequence for the perp/options-derived view, when present.
    #[serde(default)]
    pub ledger_seq: Option<u64>,
    pub perp: Option<PerpStateView>,
}

fn build_state_response(
    target: String,
    target_id: String,
    product: Product,
    backend: BackendInfo,
    backends: Option<BackendsState>,
    state: EngineState,
    perp: Option<PerpStateView>,
) -> StateResponse {
    let ledger_seq = perp.as_ref().map(|view| view.seq);
    StateResponse {
        schema_version: SCHEMA_VERSION,
        target,
        target_id,
        product,
        backend,
        backends,
        state_version: state.events.last_event_id,
        ledger_seq,
        node: state.node,
        symbol: state.symbol,
        book: state.book,
        orders: state.orders,
        stops: state.stops,
        freeze: state.freeze,
        events: state.events,
        market_data: state.market_data,
        perp,
    }
}

#[derive(Serialize, Clone)]
pub struct PerpStateView {
    pub instrument: u32,
    pub account: matchengine_perp_ledger::types::AccountView,
    pub positions: Vec<matchengine_perp_ledger::types::PositionView>,
    pub mark: Option<matchengine_perp_ledger::types::MarkPoint>,
    /// Replicated open interest / funding / insurance view. `None` before the
    /// instrument is configured.
    pub risk: Option<matchengine_perp_ledger::types::InstrumentRiskView>,
    /// The user's position risk at the replicated mark checkpoint (margin,
    /// equity, maintenance margin, liquidation price).
    pub account_risk: Option<matchengine_perp_ledger::types::PositionRisk>,
    /// Newest-first TP/SL records for the user (bounded by the poll limit).
    pub conditionals: Vec<ConditionalOrderView>,
    /// Newest-first collateral bridge transfers for the user.
    pub transfers: Vec<BridgeTransferView>,
    /// Ledger applied sequence for this per-user view.
    pub seq: u64,
}

/// The terminal's ledger-backed balance view for one user and target. A
/// target without `ledgerAddr` returns `ledger: false` and an empty list, so
/// the UI can say that enforcement is off instead of showing stale numbers.
#[derive(Deserialize)]
pub struct WalletTransferTicket {
    pub user_id: u64,
    #[serde(default)]
    pub target: String,
    /// Legacy direction (`deposit`/`withdraw`). Optional when `from`/`to`
    /// name the accounts explicitly.
    #[serde(default)]
    pub direction: String,
    /// Unified-wallet route endpoints: `spot`, `perp` or `options`.
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    pub amount: Fixed,
    #[serde(default)]
    pub client_transfer_id: Option<String>,
}

/// One durable bridge leg of a wallet transfer.
#[derive(Serialize)]
pub struct WalletTransferLeg {
    pub account: String,
    pub target: String,
    pub direction: String,
    /// Decimal string: browsers lose precision above 2^53.
    pub transfer_id: String,
    pub state: String,
    pub amount: Fixed,
    pub asset: u32,
}

#[derive(Serialize)]
pub struct WalletTransferResult {
    pub schema_version: u8,
    pub target: String,
    pub user_id: u64,
    /// Decimal string: browsers lose precision above 2^53.
    pub transfer_id: String,
    pub client_transfer_id: String,
    pub direction: String,
    pub asset: u32,
    pub state: String,
    pub from: String,
    pub to: String,
    /// Account path, e.g. `["perp","spot","options"]`.
    pub route: Vec<String>,
    pub legs: Vec<WalletTransferLeg>,
    pub message: String,
    /// True when the source leg has not reached spot yet; repeat the request
    /// with the same `client_transfer_id` to continue.
    pub resume: bool,
}

/// One row of the unified wallet history. `account` identifies the derivative
/// ledger (`perp` or `options`); `from`/`to` label the spot-hub route.
#[derive(Serialize)]
pub struct WalletTransferRow {
    pub transfer_id: String,
    pub user: u64,
    pub asset: u32,
    pub amount: Fixed,
    pub direction: String,
    pub state: String,
    pub reason: String,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub updated_seq: u64,
    pub account: String,
    pub target: String,
    pub from: String,
    pub to: String,
}

#[derive(Serialize)]
pub struct AssetsState {
    pub schema_version: u8,
    pub target: String,
    pub user_id: u64,
    /// True when the selected target itself is ledger-enforced; the ticket
    /// uses this for `Avbl`/`Max`/`ledger off`.
    pub enforced: bool,
    /// True when the response carries ledger balances, either from this target
    /// or from the account-wide fallback below.
    pub ledger: bool,
    /// Backend whose symbol supplied the asset set. It differs from `target`
    /// when the wallet shows the account-wide ledger while another symbol is
    /// selected (for example BTC/USDT balances on GBP/USD).
    pub source_target: String,
    pub balances: Vec<AssetBalance>,
    /// Shared spot-ledger balances for a perp target's collateral bridge.
    /// Additive; absent on spot/options and non-ledger responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spot_balances: Option<Vec<AssetBalance>>,
}

/// One configured engine backend and the product whose orderbook it serves.
#[derive(Serialize, Clone)]
pub struct BackendInfo {
    /// Public id alias (the contract symbol for options, the target id for
    /// spot/perp). Kept for compatibility; `symbol` is the canonical key.
    pub id: String,
    /// Canonical public API symbol (#63g).
    pub symbol: String,
    /// Internal target id (lowercase engine/feed identifier).
    #[serde(rename = "targetId")]
    pub target_id: String,
    /// Options-ledger contract id (`None` for spot/perp).
    #[serde(rename = "contractId", skip_serializing_if = "Option::is_none")]
    pub contract_id: Option<u32>,
    pub label: String,
    pub product: Product,
    pub engine_id: u64,
    pub http_addr: String,
    pub ledger_target: u64,
    pub perp_ledger: bool,
    pub perp_instrument: Option<u32>,
    pub perp_target: Option<u64>,
    pub delivery_ledger: bool,
    pub delivery_contract: Option<u32>,
    pub delivery_target: Option<u64>,
    pub delivery_expiry_ts: Option<u64>,
    pub delivery_last_trade_ts: Option<u64>,
    pub delivery_settlement_ts: Option<u64>,
    pub delivery_contract_type: Option<String>,
    pub delivery_display_alias: Option<String>,
    pub delivery_multiplier: Option<String>,
    pub options_ledger: bool,
    pub options_contract: Option<u32>,
    pub options_target: Option<u64>,
    pub options_pricer: bool,
    pub options_underlying: String,
    pub options_symbol: Option<String>,
    pub options_expiry_ts: Option<u64>,
    pub options_strike: Option<String>,
    pub options_right: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price_decimals: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price_tick: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quantity_decimals: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quantity_step: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote_decimals: Option<u8>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub phase: String,
    /// Optional regular-session calendar plus its computed open/closed state.
    #[serde(rename = "marketHours", skip_serializing_if = "Option::is_none")]
    pub market_hours: Option<MarketHoursView>,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub chain_revision: u64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub group: String,
    pub market_data: bool,
    /// Legacy snake_case feed symbol alias. Every product (including options)
    /// publishes its effective market-data symbol here (#63g).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub market_data_symbol: String,
    /// Canonical camelCase feed identity alias shared with exchangeInfo and
    /// `/md/info`.
    #[serde(rename = "marketDataSymbol")]
    pub canonical_market_data_symbol: String,
    /// Canonical camelCase precision metadata aliases. The snake_case fields
    /// above stay for `/demo/api/*` compatibility.
    #[serde(rename = "priceDecimals", skip_serializing_if = "Option::is_none")]
    pub canonical_price_decimals: Option<u8>,
    #[serde(rename = "priceTick", skip_serializing_if = "Option::is_none")]
    pub canonical_price_tick: Option<String>,
    #[serde(rename = "quantityDecimals", skip_serializing_if = "Option::is_none")]
    pub canonical_quantity_decimals: Option<u8>,
    #[serde(rename = "quantityStep", skip_serializing_if = "Option::is_none")]
    pub canonical_quantity_step: Option<String>,
    #[serde(rename = "quoteDecimals", skip_serializing_if = "Option::is_none")]
    pub canonical_quote_decimals: Option<u8>,
    /// Canonical option-contract terms (`None` for spot/perp).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub underlying: Option<String>,
    #[serde(rename = "underlyingCode", skip_serializing_if = "Option::is_none")]
    pub underlying_code: Option<String>,
    #[serde(rename = "expiryDate", skip_serializing_if = "Option::is_none")]
    pub expiry_date: Option<u64>,
    #[serde(rename = "strikePrice", skip_serializing_if = "Option::is_none")]
    pub strike_price: Option<String>,
    #[serde(rename = "side", skip_serializing_if = "Option::is_none")]
    pub option_side: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multiplier: Option<String>,
    /// Explicit canonical lifecycle status (#63h): `TRADING`, `CLOSE_ONLY`,
    /// `SETTLING`, `EXPIRED` or `HALTED`.
    #[serde(rename = "tradingStatus")]
    pub trading_status: String,
    #[serde(rename = "lastTradeTs", skip_serializing_if = "Option::is_none")]
    pub last_trade_ts: Option<u64>,
    #[serde(rename = "settlementTs", skip_serializing_if = "Option::is_none")]
    pub settlement_ts: Option<u64>,
    /// Close-only/new-risk cutoff timestamp (`lastTradeTs - cutoffMs` when the
    /// catalog carries the expiry window).
    #[serde(rename = "cutoffTime", skip_serializing_if = "Option::is_none")]
    pub cutoff_time: Option<u64>,
    /// Canonical `stepSize` alias equal to `quantityStep` (#63h).
    #[serde(rename = "stepSize", skip_serializing_if = "Option::is_none")]
    pub canonical_step_size: Option<String>,
    pub order_entry: OrderEntryMode,
    pub order_wait_ms: u64,
}

impl BackendInfo {
    /// Keeps the canonical camelCase precision/feed aliases equal to the
    /// legacy snake_case metadata fields.
    fn sync_canonical(&mut self) {
        self.canonical_market_data_symbol = self.market_data_symbol.clone();
        self.canonical_price_decimals = self.price_decimals;
        self.canonical_price_tick = self.price_tick.clone();
        self.canonical_quantity_decimals = self.quantity_decimals;
        self.canonical_quantity_step = self.quantity_step.clone();
        self.canonical_step_size = self.quantity_step.clone();
        self.canonical_quote_decimals = self.quote_decimals;
    }

    /// Merge live delivery contract terms into the catalog projection.
    pub(crate) fn apply_delivery_contract(
        &mut self,
        spec: &matchengine_delivery_ledger::types::ContractSpec,
    ) {
        self.delivery_ledger = true;
        self.delivery_contract = Some(spec.contract_id);
        self.delivery_target = Some(spec.target);
        self.delivery_expiry_ts = Some(spec.expiry_ts);
        self.delivery_last_trade_ts = Some(spec.last_trade_ts);
        self.delivery_settlement_ts = Some(spec.settlement_ts);
        self.delivery_contract_type = Some(
            serde_json::to_value(spec.contract_type)
                .ok()
                .and_then(|value| value.as_str().map(str::to_string))
                .unwrap_or_else(|| match spec.contract_type {
                    matchengine_delivery_ledger::types::DeliveryContractType::CurrentQuarter => {
                        "currentQuarter".to_string()
                    }
                    matchengine_delivery_ledger::types::DeliveryContractType::NextQuarter => {
                        "nextQuarter".to_string()
                    }
                }),
        );
        self.delivery_display_alias = Some(spec.display_alias.clone());
        self.delivery_multiplier = Some(spec.contract_multiplier.to_string());
        self.price_tick = Some(spec.price_tick.to_string());
        self.price_decimals = Some(fixed_decimal_places(spec.price_tick));
        self.quantity_step = Some(spec.qty_step.to_string());
        self.quantity_decimals = Some(fixed_decimal_places(spec.qty_step));
        let phase = self.phase.clone();
        self.trading_status = delivery_trading_status(
            Some(spec.status),
            &phase,
            spec.expiry_ts,
            Some(spec.last_trade_ts),
            Some(spec.settlement_ts),
            now_ms(),
        )
        .to_string();
        self.cutoff_time = Some(spec.expiry_ts.saturating_sub(spec.cutoff_before_expiry_ms));
        self.sync_canonical();
    }
}

/// Both demo backends. `perpetual` is `null` when the demo was started without
/// `--perp-engine`, in which case the UI disables the Perpetual product.
#[derive(Serialize, Clone)]
pub struct BackendsState {
    pub spot: Option<BackendInfo>,
    pub perpetual: Option<BackendInfo>,
    pub options: Option<BackendInfo>,
    pub delivery: Option<BackendInfo>,
    pub targets: Vec<BackendInfo>,
}

#[derive(Serialize, Clone)]
pub struct NodeState {
    pub id: u64,
    pub http_addr: String,
    pub is_leader: bool,
    pub leader_id: Option<u64>,
    pub leader_addr: Option<String>,
    pub term: u64,
    pub raft_state: String,
    pub healthy: bool,
    pub ready: bool,
}

#[derive(Serialize, Clone)]
pub struct SymbolState {
    pub config: SymbolConfig,
    pub locked: bool,
}

#[derive(Serialize, Clone)]
pub struct BookState {
    pub sequence: u64,
    pub spread: Option<Fixed>,
    pub last_trade_price: Option<Fixed>,
    pub depth: DepthState,
}

#[derive(Serialize, Clone)]
pub struct DepthState {
    pub bids: Vec<DepthLevel>,
    pub asks: Vec<DepthLevel>,
}

/// `orderbook_depth` payload: the visible book for both sides.
#[derive(Deserialize)]
struct BookDepth {
    bids: Vec<DepthLevel>,
    asks: Vec<DepthLevel>,
}

/// A resting or parked order plus its demo-side freeze/settlement estimate.
#[derive(Serialize, Clone)]
pub struct DeskOrder {
    pub order: Order,
    pub product: Product,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leverage: Option<u32>,
    pub economics: Option<OrderEconomics>,
}

/// Order context used by the desk private stream to build Binance-shaped
/// `executionReport` / `ORDER_TRADE_UPDATE` frames from engine match events.
#[derive(Clone, Debug)]
pub(crate) struct StreamOrder {
    pub user: u64,
    pub client_key: u128,
    pub intent_id: Option<u128>,
    pub client_order_id: Option<String>,
    pub engine_order: Order,
    pub price: Fixed,
    pub volume: Fixed,
    pub filled_volume: Fixed,
    pub remaining: Fixed,
    pub reduce_only: bool,
}

#[derive(Serialize, Clone)]
pub struct OrdersState {
    pub total: usize,
    pub truncated: bool,
    pub items: Vec<DeskOrder>,
}

/// Aggregate estimated freezes for every order the demo can price.
#[derive(Serialize, Clone)]
pub struct FreezeState {
    pub orders: Vec<AssetFreeze>,
    pub stops: Vec<AssetFreeze>,
    pub total: Vec<AssetFreeze>,
    pub estimated: usize,
    pub unestimated: usize,
}

#[derive(Serialize, Clone)]
pub struct EventsState {
    pub oldest_event_id: Option<EventId>,
    pub last_event_id: Option<EventId>,
    pub retained_events: usize,
    pub evictions_total: u64,
    pub retention_limit: usize,
}

#[derive(Serialize, Clone)]
pub struct MarketDataState {
    pub enabled: bool,
    pub status: Option<Value>,
}

#[derive(Serialize)]
pub struct FullBookResponse {
    pub schema_version: u8,
    pub target: String,
    pub product: Product,
    pub market_seq: u64,
    pub counts: BookCounts,
    pub bids: Vec<DeskOrder>,
    pub asks: Vec<DeskOrder>,
    pub stops: Vec<DeskOrder>,
    pub depth: DepthState,
    pub freeze: FreezeState,
    pub truncated: bool,
}

#[derive(Serialize)]
pub struct BookCounts {
    pub bids: usize,
    pub asks: usize,
    pub stops: usize,
}

#[derive(Serialize)]
pub struct EventsPage {
    pub schema_version: u8,
    pub target: String,
    pub product: Product,
    pub events: Vec<MatchEvent>,
    pub next_after: Option<EventId>,
    pub oldest_event_id: Option<EventId>,
    pub last_event_id: Option<EventId>,
    pub has_more: bool,
}

/// A place either reached the engine (`Accepted`) or has a durable ledger
/// intent whose engine outcome is not yet known (`Pending`). The latter is
/// returned as HTTP 202 and must be polled rather than retried with a new key.
pub enum PlaceOutcome {
    Accepted(OrderResult),
    Pending(PendingOrder),
}

#[derive(Serialize)]
pub struct PendingOrder {
    pub schema_version: u8,
    pub target: String,
    pub product: Product,
    pub intent_id: String,
    pub state: String,
    pub status: String,
    pub engine_sequence: Option<u64>,
    pub status_url: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_order_id: Option<String>,
}

#[derive(Serialize)]
pub struct OrderStatusResponse {
    pub schema_version: u8,
    pub target: String,
    pub product: Product,
    pub intent_id: String,
    pub state: String,
    pub status: String,
    pub engine_sequence: Option<u64>,
    pub cancel_pending: bool,
    pub amend_pending: bool,
    pub submit: String,
    pub cancel: Option<String>,
    pub amend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_order_id: Option<String>,
}

#[derive(Serialize)]
pub struct OrderResult {
    pub schema_version: u8,
    pub target: String,
    pub product: Product,
    pub sequence: Option<u64>,
    pub log_index: u64,
    pub events: Vec<MatchEvent>,
    pub events_truncated: bool,
    pub error: Option<String>,
    /// Durable ledger intent for a ledger-enforced place. Present so a client
    /// can poll `/demo/api/orders/{intent_id}` without a second lookup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent_id: Option<String>,
    /// Ledger state when the request short-circuited to an existing intent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Explicit public lifecycle enum (#63b).
    pub status: String,
    /// Durable client order id persisted with the ledger intent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_order_id: Option<String>,
    /// Current limit price when known from a ledger view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<Fixed>,
    /// Original order quantity when known from a ledger view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orig_qty: Option<Fixed>,
    /// Executed quantity when known from a ledger view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executed_qty: Option<Fixed>,
}

/// One request to the batch entry point. All tickets must name the same target
/// so the engine can apply them in one `/write_batch` entry.
#[derive(Deserialize)]
pub struct PlaceBatchTicket {
    pub orders: Vec<PlaceTicket>,
}

#[derive(Serialize)]
pub struct BatchOrderResult {
    pub intent_id: String,
    #[serde(flatten)]
    pub result: OrderResult,
}

#[derive(Serialize)]
pub struct PlaceBatchOutcome {
    pub schema_version: u8,
    pub target: String,
    pub product: Product,
    pub results: Vec<BatchOrderResult>,
    /// Present when the engine accepted the batch but the batched ledger bind
    /// failed. The intents stay pending and the outbox dispatcher recovers them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bind_error: Option<String>,
}

pub const MAX_PLACE_BATCH: usize = 64;

/// Demo-side estimate for a ticket that has not been submitted.
#[derive(Serialize)]
pub struct FreezePreview {
    pub schema_version: u8,
    pub target: String,
    pub product: Product,
    pub economics: Option<OrderEconomics>,
    pub reason: Option<String>,
}

#[derive(Deserialize)]
pub struct PlaceTicket {
    pub side: OrderSide,
    pub user_id: u64,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub leverage: Option<u32>,
    #[serde(rename = "type")]
    pub order_type: OrderType,
    #[serde(default)]
    pub tif: String,
    #[serde(default)]
    pub price: Option<Fixed>,
    pub volume: Fixed,
    #[serde(default)]
    pub volume_unit: VolumeUnit,
    #[serde(default)]
    pub post_only: bool,
    /// Perpetual only: reduce or close the current position without reserving
    /// initial margin and without allowing a flip.
    #[serde(default)]
    pub reduce_only: bool,
    #[serde(default)]
    pub stop_price: Option<Fixed>,
    #[serde(default)]
    pub display_volume: Option<Fixed>,
    #[serde(default)]
    pub expiry_ms: Option<u64>,
    #[serde(default)]
    pub maker_fee_rate: Fixed,
    #[serde(default)]
    pub taker_fee_rate: Fixed,
    #[serde(default)]
    pub client_order_id: Option<String>,
    /// Per-request opt-in wait for the ledger dispatcher bind. Overrides the
    /// process-wide `--order-wait-ms`; a timed-out wait returns HTTP 202 with
    /// the durable intent status URL. Capped at 300 s.
    #[serde(default)]
    pub wait_ms: Option<u64>,
}

impl PlaceTicket {
    fn build_order(&self, symbol_id: u32) -> Result<Order, ApiError> {
        let tif = parse_tif(&self.tif, self.expiry_ms)?;
        let maker_fee_rate = validate_fee_rate(self.maker_fee_rate, "maker_fee_rate")?;
        let taker_fee_rate = validate_fee_rate(self.taker_fee_rate, "taker_fee_rate")?;

        let mut order = Order::new(self.side, self.price.unwrap_or(Fixed::ZERO), self.volume, 0);
        order.owner_id = Some(self.user_id);
        order.live = self.order_type;
        order.symbol_id = symbol_id;
        order.volume_unit = self.volume_unit;
        order.tif = tif;
        order.post_only = self.post_only;
        order.stop_price = self.stop_price.unwrap_or(Fixed::ZERO);
        order.display_volume = self.display_volume.unwrap_or(Fixed::ZERO);
        order.maker_fee_rate = maker_fee_rate;
        order.taker_fee_rate = taker_fee_rate;
        order.timestamp = now_ms();
        Ok(order)
    }
}

#[derive(Deserialize)]
pub struct ConditionalTicket {
    pub user_id: u64,
    #[serde(default)]
    pub target: String,
    pub side: OrderSide,
    #[serde(default)]
    pub leverage: Option<u32>,
    #[serde(rename = "type")]
    pub order_type: OrderType,
    #[serde(default)]
    pub tif: String,
    pub price: Fixed,
    pub volume: Fixed,
    pub trigger_price: Fixed,
    /// `take_profit`/`stop_loss` (the ledger's `TriggerKind` spellings are
    /// also accepted).
    pub trigger_kind: String,
    #[serde(default)]
    pub reduce_only: bool,
    #[serde(default)]
    pub maker_fee_rate: Fixed,
    #[serde(default)]
    pub taker_fee_rate: Fixed,
    #[serde(default)]
    pub client_order_id: Option<String>,
}

#[derive(Serialize)]
pub struct PerpConditionalOutcome {
    pub schema_version: u8,
    pub target: String,
    pub product: Product,
    pub order_id: String,
    pub state: String,
    pub status_url: String,
    pub message: String,
}

fn parse_trigger_kind(value: &str) -> Result<TriggerKind, ApiError> {
    match value.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "take_profit" | "takeprofit" | "tp" => Ok(TriggerKind::TakeProfit),
        "stop_loss" | "stoploss" | "sl" => Ok(TriggerKind::StopLoss),
        other => Err(ApiError::bad_request(format!(
            "invalid trigger kind {other:?}; expected take_profit or stop_loss"
        ))),
    }
}

#[derive(Deserialize)]
pub struct CancelTicket {
    pub user_id: u64,
    #[serde(default)]
    pub target: String,
    pub side: OrderSide,
    pub price: Fixed,
    pub sequence: u64,
    /// Optional bounded wait (`0..=2000` ms) for the cancel outcome.
    #[serde(default)]
    pub wait_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelOutcomeEntry {
    pub order_id: u64,
    pub client_order_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent_id: Option<String>,
    pub status: String,
    pub code: i64,
    pub msg: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CancelOutcomeReport {
    pub cancelled: Vec<CancelOutcomeEntry>,
    pub pending: Vec<CancelOutcomeEntry>,
    pub errors: Vec<CancelOutcomeEntry>,
}

#[derive(Deserialize)]
pub struct BatchCancelTicket {
    pub orders: Vec<CancelTicket>,
}

#[derive(Serialize)]
pub struct BatchCancelOutcome {
    pub schema_version: u8,
    pub target: String,
    pub results: Vec<BatchOrderResult>,
}

pub const MAX_CANCEL_BATCH: usize = 128;

#[derive(Deserialize)]
pub struct AmendTicket {
    pub user_id: u64,
    #[serde(default)]
    pub target: String,
    pub side: OrderSide,
    pub price: Fixed,
    pub sequence: u64,
    #[serde(default)]
    pub new_price: Option<Fixed>,
    #[serde(default)]
    pub new_volume: Option<Fixed>,
    /// Optional bounded wait (`0..=2000` ms) for the amend outcome.
    #[serde(default)]
    pub wait_ms: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    use matchengine_raft::order_book::FeeAssetPolicy;

    fn target(id: &str, product: Product, engine_id: u64, engine: &str) -> TargetSpec {
        TargetSpec {
            id: id.to_string(),
            label: id.to_uppercase(),
            engine: engine.to_string(),
            engine_id,
            product,
            phase: String::new(),
            chain_revision: 0,
            group: String::new(),
            engine_members: Vec::new(),
            ledger_addr: None,
            ledger_target: None,
            perp_ledger_addr: None,
            perp_instrument: None,
            perp_target: None,
            perp_mark_addr: None,
            delivery_ledger_addr: None,
            delivery_ledger_shards: Vec::new(),
            delivery_contract: None,
            delivery_target: None,
            delivery_mark_addr: None,
            delivery_expiry_ts: None,
            delivery_last_trade_ts: None,
            delivery_settlement_ts: None,
            delivery_contract_type: None,
            delivery_display_alias: None,
            delivery_multiplier: None,
            options_ledger_addr: None,
            options_contract: None,
            options_target: None,
            options_pricer_addr: None,
            market_data_addr: None,
            market_data_symbol: None,
            options_underlying: None,
            options_expiry_ts: None,
            options_strike: None,
            options_right: None,
            options_multiplier: None,
            options_last_trade_ts: None,
            options_settlement_ts: None,
            options_cutoff_time: None,
            price_decimals: None,
            price_tick: None,
            quantity_decimals: None,
            quantity_step: None,
            quote_decimals: None,
            order_entry: None,
            ledger_shards: Vec::new(),
            perp_ledger_shards: Vec::new(),

            market_hours: None,
        }
    }

    #[test]
    fn spot_wallet_asset_codes_include_perp_bridge_collateral() {
        let mut spot = target("gbpusd", Product::Spot, 1, "127.0.0.1:1");
        spot.label = "GBP/USD".to_string();
        let mut perp = target("btcusdt-perp", Product::Perpetual, 2, "127.0.0.1:2");
        perp.label = "BTC/USDT Perp".to_string();
        let backends = vec![
            std::sync::Arc::new(EngineBackend::new(spot)),
            std::sync::Arc::new(EngineBackend::new(perp)),
        ];
        let codes = spot_wallet_asset_codes(&backends, &["GBP".to_string(), "USD".to_string()]);
        assert!(codes.iter().any(|code| code == "GBP"));
        assert!(codes.iter().any(|code| code == "USD"));
        assert!(codes.iter().any(|code| code == "USDT"));
        assert_eq!(codes.iter().filter(|code| *code == "USDT").count(), 1);
        assert_eq!(codes.iter().filter(|code| *code == "USD").count(), 1);
    }

    fn amended_event(previous: u64, current: u64) -> MatchEvent {
        let mut event = kind_event(MatchEventKind::Amended, current);
        event.previous_sequence = Some(previous);
        event
    }

    #[test]
    fn history_follows_multiple_reprices_without_claiming_other_orders() {
        let mut refs = HashMap::from([(
            15,
            HistoryOrderRef {
                user: 7,
                intent_id: 42,
                client_order_id: Some("maker".into()),
                time: 123,
            },
        )]);
        let events = [
            amended_event(10, 12),
            amended_event(11, 13),
            amended_event(12, 12),
            amended_event(12, 15),
        ];
        HistoryOrderRef::include_prior_sequences(&mut refs, &events);
        assert_eq!(refs.len(), 3);
        for sequence in [10, 12, 15] {
            assert_eq!(refs[&sequence].intent_id, 42);
            assert_eq!(refs[&sequence].client_order_id.as_deref(), Some("maker"));
        }
    }

    fn kind_event(kind: MatchEventKind, sequence: u64) -> MatchEvent {
        MatchEvent {
            event_id: EventId {
                log_index: 3,
                ordinal: 0,
            },
            kind,
            order_sequence: sequence,
            side: OrderSide::Buy,
            counterparty_sequence: None,
            previous_sequence: None,
            price: Fixed::from_units(1),
            volume: Fixed::from_units(1),
            quote_volume: Fixed::ZERO,
            volume_unit: VolumeUnit::Base,
            taker_fee_asset: None,
            maker_fee_asset: None,
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
            error: Default::default(),
            reason: None,
        }
    }

    fn account_ticket(from: Option<&str>, to: Option<&str>) -> WalletTransferTicket {
        WalletTransferTicket {
            user_id: 1,
            target: String::new(),
            direction: String::new(),
            from: from.map(str::to_string),
            to: to.map(str::to_string),
            amount: Fixed::from_units(1),
            client_transfer_id: None,
        }
    }

    #[tokio::test]
    async fn wallet_ticket_resolves_explicit_and_legacy_accounts() {
        let mut spot = target("gbpusd", Product::Spot, 1, "127.0.0.1:21001");
        spot.ledger_addr = Some("http://127.0.0.1:27000".to_string());
        let mut perp = target("btcusdt-perp", Product::Perpetual, 2, "127.0.0.1:21002");
        perp.perp_ledger_addr = Some("http://127.0.0.1:27200".to_string());
        perp.perp_instrument = Some(1);
        perp.perp_target = Some(1);
        let mut options = target("qqq-600c", Product::Options, 3, "127.0.0.1:21003");
        options.options_ledger_addr = Some("http://127.0.0.1:27400".to_string());
        options.options_contract = Some(41);
        options.options_target = Some(71);
        let app = DemoApp::new(vec![spot, perp, options]);

        assert_eq!(
            (TransferAccount::Spot, TransferAccount::Options),
            app.transfer_accounts(&WalletTransferTicket {
                target: "qqq-600c".to_string(),
                direction: "deposit".to_string(),
                ..account_ticket(None, None)
            })
            .unwrap()
        );
        assert_eq!(
            (TransferAccount::Perp, TransferAccount::Spot),
            app.transfer_accounts(&WalletTransferTicket {
                target: "btcusdt-perp".to_string(),
                direction: "withdraw".to_string(),
                ..account_ticket(None, None)
            })
            .unwrap()
        );
        assert_eq!(
            (TransferAccount::Perp, TransferAccount::Options),
            app.transfer_accounts(&account_ticket(Some("perp"), Some("options")))
                .unwrap()
        );
        assert_eq!(
            (TransferAccount::Options, TransferAccount::Perp),
            app.transfer_accounts(&account_ticket(Some("options"), Some("perpetual")))
                .unwrap()
        );
        assert!(
            app.transfer_accounts(&account_ticket(Some("spot"), None))
                .is_err()
        );
        assert!(TransferAccount::parse("futures").is_err());
    }

    #[test]
    fn hub_result_marks_the_spot_route_and_completion() {
        let leg = WalletTransferLeg {
            account: "perp".to_string(),
            target: "btcusdt-perp".to_string(),
            direction: "withdraw".to_string(),
            transfer_id: "7".to_string(),
            state: "complete".to_string(),
            amount: Fixed::from_units(5),
            asset: 9,
        };
        let result = wallet_transfer_result(
            1,
            "ref".to_string(),
            TransferAccount::Perp,
            TransferAccount::Options,
            vec![leg],
            String::new(),
            false,
        );
        assert_eq!(result.route, vec!["perp", "spot", "options"]);
        assert_eq!(result.state, "complete");
        assert_eq!(result.from, "perp");
        assert_eq!(result.to, "options");
    }

    #[tokio::test]
    async fn pending_place_response_points_at_the_durable_intent() {
        let mut spec = target("btcusdt", Product::Spot, 1, "127.0.0.1:21001");
        spec.ledger_addr = Some("127.0.0.1:27000".to_string());
        spec.ledger_target = Some(11);
        let backend = EngineBackend::new(spec);
        let outcome = backend.pending_order(
            &LedgerIntent {
                order_id: 42,
                state: OrderState::PendingSubmit,
            },
            Some(7),
            "pending_submit",
            "engine outcome unknown",
        );
        match outcome {
            PlaceOutcome::Pending(pending) => {
                assert_eq!(pending.intent_id, "42");
                assert_eq!(pending.state, "pending_submit");
                assert_eq!(pending.engine_sequence, Some(7));
                assert_eq!(pending.status_url, "/api/v1/orders/42?target=btcusdt");
                assert_eq!(pending.message, "engine outcome unknown");
            }
            PlaceOutcome::Accepted(_) => panic!("expected a pending outcome"),
        }
    }

    #[test]
    fn target_engine_members_enable_raft_failover_client() {
        let mut target = target("gbpusd", Product::Spot, 0, "http://engine-0:21001");
        target.engine_members = vec![
            EngineMemberSpec {
                node_id: 0,
                addr: "http://engine-0:21001".to_string(),
            },
            EngineMemberSpec {
                node_id: 1,
                addr: "engine-1:21001".to_string(),
            },
        ];
        let backend = EngineBackend::new(target);
        let members = backend.client.members();
        assert_eq!(2, members.len());
        assert_eq!("engine-0:21001", members[0].1);
        assert_eq!("engine-1:21001", members[1].1);
        assert_eq!((0, "engine-0:21001".to_string()), backend.client.leader());
    }

    fn order(side: OrderSide, price: i128, volume: i128, sequence: u64) -> Order {
        Order::new(
            side,
            Fixed::from_units(price),
            Fixed::from_units(volume),
            sequence,
        )
    }

    fn spot_economics(order: &Order, symbol: &SymbolConfig) -> Option<OrderEconomics> {
        estimate_order_economics(order, symbol, Product::Spot, 1)
    }

    #[test]
    fn cached_pages_filter_by_owner_and_keep_newest_first() {
        let mut first = order(OrderSide::Buy, 100, 1, 1);
        first.owner_id = Some(1);
        let mut second = order(OrderSide::Buy, 100, 1, 2);
        second.owner_id = Some(2);
        let mut third = order(OrderSide::Sell, 101, 1, 3);
        third.owner_id = Some(1);
        let mut stop = order(OrderSide::Sell, 99, 1, 4);
        stop.owner_id = Some(1);

        let page = page_from_book(&[first, second, third], &[stop], StateBook::Orders, Some(1));
        assert_eq!(2, page.total);
        assert_eq!(
            vec![3, 1],
            page.orders
                .iter()
                .map(|order| order.sequence)
                .collect::<Vec<_>>()
        );

        let all = page_from_book(&[first, second, third], &[stop], StateBook::Orders, None);
        assert_eq!(3, all.total);

        let stops = page_from_book(&[first, second, third], &[stop], StateBook::Stops, Some(1));
        assert_eq!(1, stops.total);
        assert_eq!(4, stops.orders[0].sequence);
    }

    #[test]
    fn cancel_request_id_includes_side_and_price() {
        let sell = order(OrderSide::Sell, 1, 1, 7);
        let key = cancel_request_id(&sell, None);
        assert_eq!(key, cancel_request_id(&sell, None));
        assert!(key.contains("sell"), "{key}");
        assert!(key.ends_with(":7"), "{key}");

        let buy = order(OrderSide::Buy, 1, 1, 7);
        assert_ne!(key, cancel_request_id(&buy, None));

        let amended = order(OrderSide::Sell, 2, 1, 7);
        assert_ne!(key, cancel_request_id(&amended, None));

        let ledger_key = cancel_request_id(&sell, Some(42));
        assert!(ledger_key.contains(":42:"), "{ledger_key}");
        assert_ne!(key, ledger_key);
    }

    #[test]
    fn amend_request_id_includes_the_current_order_identity() {
        let sell = order(OrderSide::Sell, 1, 1, 7);
        let key = amend_request_id(&sell, None, Some(Fixed::from_units(2)), None);
        assert_eq!(
            key,
            amend_request_id(&sell, None, Some(Fixed::from_units(2)), None)
        );
        assert!(key.starts_with("amend:7:"), "{key}");

        let buy = order(OrderSide::Buy, 1, 1, 7);
        assert_ne!(
            key,
            amend_request_id(&buy, None, Some(Fixed::from_units(2)), None)
        );

        let moved = order(OrderSide::Sell, 3, 1, 7);
        assert_ne!(
            key,
            amend_request_id(&moved, None, Some(Fixed::from_units(2)), None)
        );

        assert_ne!(
            key,
            amend_request_id(&sell, Some(42), Some(Fixed::from_units(2)), None)
        );
        assert_ne!(
            key,
            amend_request_id(
                &sell,
                None,
                Some(Fixed::from_units(2)),
                Some(Fixed::from_units(1))
            )
        );
    }

    #[test]
    fn cached_state_filters_orders_by_owner() {
        let symbol = SymbolConfig::default();
        let mut alice_order = order(OrderSide::Buy, 100, 1, 1);
        alice_order.owner_id = Some(7);
        let mut bob_order = order(OrderSide::Buy, 99, 1, 2);
        bob_order.owner_id = Some(8);
        let alice_econ = spot_economics(&alice_order, &symbol);
        let bob_econ = spot_economics(&bob_order, &symbol);
        let entries = vec![
            DeskOrder {
                order: alice_order,
                product: Product::Spot,
                leverage: None,
                economics: alice_econ,
            },
            DeskOrder {
                order: bob_order,
                product: Product::Spot,
                leverage: None,
                economics: bob_econ,
            },
        ];
        let state = EngineState {
            node: NodeState {
                id: 1,
                http_addr: "127.0.0.1:21001".into(),
                is_leader: true,
                leader_id: Some(1),
                leader_addr: None,
                term: 1,
                raft_state: "Leader".into(),
                healthy: true,
                ready: true,
            },
            symbol: SymbolState {
                config: symbol,
                locked: true,
            },
            book: BookState {
                sequence: 2,
                spread: None,
                last_trade_price: None,
                depth: DepthState {
                    bids: Vec::new(),
                    asks: Vec::new(),
                },
            },
            orders: OrdersState {
                total: entries.len(),
                truncated: false,
                items: entries,
            },
            stops: OrdersState {
                total: 0,
                truncated: false,
                items: Vec::new(),
            },
            freeze: FreezeState {
                orders: Vec::new(),
                stops: Vec::new(),
                total: Vec::new(),
                estimated: 0,
                unestimated: 0,
            },
            events: EventsState {
                oldest_event_id: None,
                last_event_id: None,
                retained_events: 0,
                evictions_total: 0,
                retention_limit: 262_144,
            },
            market_data: MarketDataState {
                enabled: false,
                status: None,
            },
        };

        let alice = state.clone().for_user(Some(7));
        assert_eq!(1, alice.orders.items.len());
        assert_eq!(1, alice.orders.total);
        assert_eq!(Some(7), alice.orders.items[0].order.owner_id);

        let bob = state.for_user(Some(8));
        assert_eq!(1, bob.orders.items.len());
        assert_eq!(2, bob.orders.items[0].order.sequence);
    }

    #[test]
    fn display_cap_keeps_the_newest_sequences() {
        let symbol = SymbolConfig::default();
        let entries: Vec<DeskOrder> = (0..(MAX_STATE_ORDERS as u64 + 5))
            .map(|index| {
                let mut order = order(OrderSide::Sell, 100, 1, index + 1);
                order.owner_id = Some(1);
                DeskOrder {
                    order,
                    product: Product::Spot,
                    leverage: None,
                    economics: None,
                }
            })
            .collect();
        let state = EngineState {
            node: NodeState {
                id: 1,
                http_addr: "127.0.0.1:21001".into(),
                is_leader: true,
                leader_id: Some(1),
                leader_addr: None,
                term: 1,
                raft_state: "Leader".into(),
                healthy: true,
                ready: true,
            },
            symbol: SymbolState {
                config: symbol,
                locked: true,
            },
            book: BookState {
                sequence: 1,
                spread: None,
                last_trade_price: None,
                depth: DepthState {
                    bids: Vec::new(),
                    asks: Vec::new(),
                },
            },
            orders: OrdersState {
                total: entries.len(),
                truncated: false,
                items: entries,
            },
            stops: OrdersState {
                total: 0,
                truncated: false,
                items: Vec::new(),
            },
            freeze: FreezeState {
                orders: Vec::new(),
                stops: Vec::new(),
                total: Vec::new(),
                estimated: 0,
                unestimated: 0,
            },
            events: EventsState {
                oldest_event_id: None,
                last_event_id: None,
                retained_events: 0,
                evictions_total: 0,
                retention_limit: 262_144,
            },
            market_data: MarketDataState {
                enabled: false,
                status: None,
            },
        };
        let view = state.for_user(Some(1));
        assert_eq!(MAX_STATE_ORDERS + 5, view.orders.total);
        assert!(view.orders.truncated);
        assert_eq!(MAX_STATE_ORDERS, view.orders.items.len());
        assert_eq!(
            (MAX_STATE_ORDERS + 5) as u64,
            view.orders.items[0].order.sequence
        );
        assert_eq!(6, view.orders.items[MAX_STATE_ORDERS - 1].order.sequence);
    }

    #[test]
    fn time_in_force_parsing() {
        assert_eq!(TimeInForce::Gtc, parse_tif("GTC", None).unwrap());
        assert_eq!(TimeInForce::Gtc, parse_tif("", None).unwrap());
        assert_eq!(TimeInForce::Ioc, parse_tif("ioc", None).unwrap());
        assert_eq!(TimeInForce::Fok, parse_tif("FOK", None).unwrap());
        assert_eq!(TimeInForce::Day, parse_tif("Day", None).unwrap());
        assert_eq!(TimeInForce::Gtd(42), parse_tif("GTD", Some(42)).unwrap());
        assert!(parse_tif("GTD", None).is_err());
        assert!(parse_tif("GTD", Some(0)).is_err());
        assert!(parse_tif("forever", None).is_err());
    }

    #[test]
    fn fee_rates_are_exact_fractions() {
        let maker: Fixed = "0.001".parse().unwrap();
        let taker: Fixed = "0.002".parse().unwrap();
        assert_eq!(1_000_000_000_000_000, maker.raw());
        assert_eq!(2_000_000_000_000_000, taker.raw());
        assert_eq!(maker, validate_fee_rate(maker, "maker_fee_rate").unwrap());
        assert_eq!(
            -1_000_000_000_000_000_000,
            validate_fee_rate("-1".parse().unwrap(), "maker_fee_rate")
                .unwrap()
                .raw()
        );
        assert!(validate_fee_rate("1.000000000000000001".parse().unwrap(), "x").is_err());
        assert!(validate_fee_rate("-1.1".parse().unwrap(), "x").is_err());
        assert_eq!(0, validate_fee_rate(Fixed::ZERO, "x").unwrap().raw());
    }

    #[test]
    fn desk_order_serializes_economics_alongside_order_fields() {
        let symbol = SymbolConfig::default();
        let order = order(OrderSide::Buy, 100, 1, 7);
        let entry = DeskOrder {
            order,
            product: Product::Spot,
            leverage: None,
            economics: spot_economics(&order, &symbol),
        };
        let value = serde_json::to_value(&entry).unwrap();
        assert_eq!(7, value["order"]["sequence"]);
        assert_eq!("100", value["order"]["price"]);
        assert_eq!("spot", value["product"]);
        assert!(value.get("leverage").is_none());
        assert_eq!("USDT", value["economics"]["freeze"]["asset"]);
        assert_eq!("100", value["economics"]["freeze"]["amount"]);
        assert_eq!("BTC", value["economics"]["taker"]["fee"]["asset"]);
    }

    #[test]
    fn perpetual_desk_order_serializes_margin_terms() {
        let symbol = SymbolConfig::default().with_fee_asset_policy(FeeAssetPolicy::Quote);
        let mut order = order(OrderSide::Buy, 100, 1, 8);
        order.maker_fee_rate = "0.002".parse().unwrap();
        order.taker_fee_rate = "0.002".parse().unwrap();
        let entry = DeskOrder {
            order,
            product: Product::Perpetual,
            leverage: Some(10),
            economics: estimate_order_economics(&order, &symbol, Product::Perpetual, 10),
        };
        let value = serde_json::to_value(&entry).unwrap();
        assert_eq!("perpetual", value["product"]);
        assert_eq!(10, value["leverage"]);
        assert_eq!("USDT", value["economics"]["freeze"]["asset"]);
        assert_eq!("10.2", value["economics"]["freeze"]["amount"]);
        assert_eq!(
            "perpetual_margin_plus_fee",
            value["economics"]["freeze"]["basis"]
        );
        assert!(value["economics"]["taker"].is_null());
        assert_eq!(10, value["economics"]["perpetual"]["leverage"]);
        assert_eq!("10", value["economics"]["perpetual"]["initial_margin"]);
        assert_eq!("0.2", value["economics"]["perpetual"]["fee"]["amount"]);
    }

    #[test]
    fn ticket_target_defaults_empty_and_accepts_perpetual_leverage() {
        let spot: PlaceTicket = serde_json::from_str(
            r#"{"side":"Buy","user_id":1,"type":"Limit","volume":"1","price":"100"}"#,
        )
        .unwrap();
        assert_eq!("", spot.target);
        assert_eq!(None, spot.leverage);

        let perpetual: PlaceTicket = serde_json::from_str(
            r#"{"side":"Sell","user_id":1,"target":"perpetual","leverage":10,"type":"Limit","volume":"1","price":"100"}"#,
        )
        .unwrap();
        assert_eq!("perpetual", perpetual.target);
        assert_eq!(Some(10), perpetual.leverage);
    }

    #[test]
    fn cancel_and_amend_tickets_default_target_and_keep_sequence() {
        let cancel: CancelTicket =
            serde_json::from_str(r#"{"side":"Buy","user_id":1,"price":"100","sequence":7}"#)
                .unwrap();
        assert_eq!("", cancel.target);
        assert_eq!(7, cancel.sequence);

        let amend: AmendTicket = serde_json::from_str(
            r#"{"target":"perpetual","side":"Sell","user_id":1,"price":"100","sequence":8,"new_price":"101"}"#,
        )
        .unwrap();
        assert_eq!("perpetual", amend.target);
        assert_eq!(Some(Fixed::from_units(101)), amend.new_price);
    }

    #[test]
    fn every_user_is_served_and_orders_carry_the_owner() {
        let ticket: PlaceTicket = serde_json::from_str(
            r#"{"side":"Buy","user_id":150,"type":"Limit","volume":"1","price":"100"}"#,
        )
        .unwrap();
        let order = ticket.build_order(0).unwrap();
        assert_eq!(Some(150), order.owner_id);
    }

    #[test]
    fn target_file_parses_the_live_contract_group_projection() {
        let file: TargetsFile = serde_json::from_str(
            r#"{
                "catalogRevision": 9,
                "groups": [{"family": "QQQ-261225", "chainRevision": 9}],
                "targets": [{
                    "id": "QQQ-261225-600-C",
                    "engine": "127.0.0.1:24403",
                    "product": "options",
                    "phase": "close_only",
                    "chainRevision": 9,
                    "group": "QQQ-261225",
                    "optionsContract": 1
                }]
            }"#,
        )
        .unwrap();
        assert_eq!(9, file.catalog_revision);
        assert_eq!("close_only", file.targets[0].phase);
        assert_eq!(9, file.targets[0].chain_revision);
        assert_eq!("QQQ-261225", file.targets[0].group);
    }

    #[test]
    fn a_reverted_catalog_revision_keeps_the_applied_targets() {
        let app = DemoApp::new(vec![target("spot", Product::Spot, 1, "127.0.0.1:24401")]);
        let updated = vec![target("spot", Product::Spot, 1, "127.0.0.1:24402")];
        app.reload_targets_at(updated.clone(), 9).unwrap();
        assert_eq!(
            "127.0.0.1:24402",
            app.backends().spot.expect("spot").http_addr
        );
        let error = app.reload_targets_at(updated.clone(), 8).unwrap_err();
        assert!(error.contains("older"), "{error}");
        assert_eq!(
            "127.0.0.1:24402",
            app.backends().spot.expect("spot").http_addr
        );
        app.reload_targets_at(updated, 10).unwrap();
    }

    #[test]
    fn trading_status_maps_phases_and_option_cutoff() {
        use matchengine_options_ledger::types::ContractStatus;
        for (phase, expected) in [
            ("", "TRADING"),
            ("trading", "TRADING"),
            ("listed", "TRADING"),
            ("ready", "TRADING"),
            ("feed_pending", "TRADING"),
            ("close_only", "CLOSE_ONLY"),
            ("settling", "SETTLING"),
            ("expired", "EXPIRED"),
            ("settled", "EXPIRED"),
            ("delisted", "EXPIRED"),
            ("closed", "CLOSED"),
            ("unavailable", "HALTED"),
            ("halted", "HALTED"),
        ] {
            assert_eq!(expected, trading_status_for_phase(phase), "{phase}");
        }
        let expiry = 1_800_000_000_000u64;
        let last = 1_799_999_000_000u64;
        assert_eq!(
            "TRADING",
            option_trading_status(
                Some(ContractStatus::Trading),
                "trading",
                expiry,
                Some(last),
                last - 1
            )
        );
        assert_eq!(
            "CLOSE_ONLY",
            option_trading_status(
                Some(ContractStatus::Trading),
                "trading",
                expiry,
                Some(last),
                last
            )
        );
        assert_eq!(
            "EXPIRED",
            option_trading_status(
                Some(ContractStatus::Trading),
                "trading",
                expiry,
                Some(last),
                expiry
            )
        );
        assert_eq!(
            "CLOSE_ONLY",
            option_trading_status(Some(ContractStatus::CloseOnly), "", expiry, Some(last), 0)
        );
        assert_eq!(
            "SETTLING",
            option_trading_status(Some(ContractStatus::Settling), "", expiry, Some(last), last)
        );
        assert_eq!(
            "EXPIRED",
            option_trading_status(Some(ContractStatus::Settled), "", expiry, Some(last), 0)
        );
        assert_eq!(
            "HALTED",
            option_trading_status(Some(ContractStatus::Listed), "", expiry, Some(last), 0)
        );
        assert_eq!(
            "HALTED",
            option_trading_status(Some(ContractStatus::ExpiryHalt), "", expiry, Some(last), 0)
        );
        assert_eq!(
            "CLOSE_ONLY",
            option_trading_status(None, "trading", expiry, Some(last), last)
        );
        assert_eq!(
            "EXPIRED",
            option_trading_status(None, "trading", expiry, Some(last), expiry)
        );
        assert_eq!(
            "HALTED",
            option_trading_status(None, "unavailable", expiry, Some(last), 0)
        );
    }

    #[test]
    fn backend_info_carries_the_live_contract_group_projection() {
        let mut option = target("qqq-261225-600-c", Product::Options, 1, "127.0.0.1:24403");
        option.phase = "close_only".to_string();
        option.chain_revision = 42;
        option.group = "QQQ-261225".to_string();
        option.options_contract = Some(1);
        option.options_underlying = Some("QQQ".to_string());
        let app = DemoApp::new(vec![option]);
        let info = app.backends().options.expect("options target");
        assert_eq!("close_only", info.phase);
        assert_eq!(42, info.chain_revision);
        assert_eq!("QQQ-261225", info.group);
    }

    #[test]
    fn demo_app_reports_all_targets_and_their_products() {
        let spot_only = DemoApp::new(vec![target("spot", Product::Spot, 1, "127.0.0.1:24401")]);
        let backends = spot_only.backends();
        let spot = backends.spot.expect("spot target");
        assert_eq!("spot", spot.id);
        assert_eq!("127.0.0.1:24401", spot.http_addr);
        assert_eq!(1, backends.targets.len());
        assert!(backends.perpetual.is_none());
        assert!(spot_only.backend("perpetual").is_err());

        let pair = DemoApp::new(vec![
            target("spot", Product::Spot, 1, "127.0.0.1:24401"),
            target("perpetual", Product::Perpetual, 2, "127.0.0.1:24402"),
        ]);
        let backends = pair.backends();
        assert_eq!(2, backends.targets.len());
        let perpetual = backends.perpetual.expect("perpetual target");
        assert_eq!("perpetual", perpetual.id);
        assert_eq!(2, perpetual.engine_id);
        assert_eq!("127.0.0.1:24402", perpetual.http_addr);
    }

    #[test]
    fn ready_payload_is_o1_and_tracks_target_reloads() {
        let app = DemoApp::new(vec![target("spot", Product::Spot, 1, "127.0.0.1:24401")]);
        assert_eq!(1, app.target_count());
        let (ready, body) = app.ready_payload();
        assert!(ready);
        assert_eq!(1, body["targets"]);
        assert_eq!(true, body["ready"]);
        app.reload_targets(vec![
            target("spot", Product::Spot, 1, "127.0.0.1:24401"),
            target("qqq-261225-600-c", Product::Options, 2, "127.0.0.1:24402"),
        ])
        .unwrap();
        assert_eq!(2, app.target_count());
        let (ready, body) = app.ready_payload();
        assert!(ready);
        assert_eq!(2, body["targets"]);
        assert!(app.health_state().ready());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ledger_phase_refresh_never_blocks_catalog_reads() {
        // A listening socket that never accepts/responds makes each ledger
        // phase probe wait for its 750ms timeout.
        let blackhole = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = blackhole.local_addr().unwrap();
        let mut targets = Vec::new();
        for index in 0..8u32 {
            let mut option = target(
                &format!("qqq-261225-{}-c", 600 + index),
                Product::Options,
                10 + u64::from(index),
                "127.0.0.1:24403",
            );
            option.options_ledger_addr = Some(format!("http://{addr}"));
            option.options_contract = Some(index + 1);
            option.options_target = Some(u64::from(index + 1));
            option.options_underlying = Some("QQQ".to_string());
            option.options_expiry_ts = Some(1_798_156_800_000);
            option.options_strike = Some((600 + index).to_string());
            option.options_right = Some("call".to_string());
            option.options_multiplier = Some("100".to_string());
            option.options_last_trade_ts = Some(1_798_070_400_000);
            option.options_settlement_ts = Some(1_798_243_200_000);
            option.options_cutoff_time = Some(1_798_070_400_000);
            option.price_decimals = Some(2);
            option.price_tick = Some("0.01".to_string());
            option.quantity_decimals = Some(0);
            option.quantity_step = Some("1".to_string());
            option.quote_decimals = Some(2);
            option.phase = "trading".to_string();
            targets.push(option);
        }
        let app = Arc::new(DemoApp::new_with_config(
            targets,
            OrderEntryMode::Ledger,
            Duration::ZERO,
        ));
        assert_eq!(8, app.target_count());
        assert!(app.phase_refresh_needed());
        let refresher = tokio::spawn(app.clone().run_phase_refresher());
        app.trigger_phase_refresh();
        let started = Instant::now();
        let backends = app.backends_resolved().await;
        assert_eq!(8, backends.targets.len());
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "catalog read waited for ledger phase probes: {:?}",
            started.elapsed()
        );
        // The background pass marks the unreachable ledger unavailable.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        loop {
            let phase = app.backends().options.expect("options").phase;
            if phase == "unavailable" {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "phase refresh never completed; phase={phase:?}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        refresher.abort();
        drop(blackhole);
    }

    #[tokio::test]
    async fn options_symbol_resolves_from_catalog_terms_without_a_ledger_read() {
        let mut options = target("qqq-650c", Product::Options, 3, "127.0.0.1:21003");
        // A dead ledger address proves the catalog match does not fall back to
        // probing every backend's contract.
        options.options_ledger_addr = Some("http://127.0.0.1:9".to_string());
        options.options_contract = Some(11);
        options.options_target = Some(11);
        options.options_underlying = Some("QQQ".to_string());
        options.options_expiry_ts = Some(1_798_156_800_000);
        options.options_strike = Some("650".to_string());
        options.options_right = Some("call".to_string());
        let app = DemoApp::new(vec![options]);

        let backend = app
            .options_backend_by_symbol("QQQ-261225-650-C")
            .await
            .expect("catalog match");
        assert_eq!("qqq-650c", backend.id);
        assert_eq!("QQQ-261225-650-C", backend.public_id());
        assert_eq!("QQQ-261225-650-C", backend.public_label());
        assert_eq!("QQQ-261225-650-C", backend.info().id);
        assert_eq!("QQQ-261225-650-C", backend.info().label);
        assert_eq!(Some(1_798_156_800_000), backend.info().options_expiry_ts);
        assert_eq!(Some("650".to_string()), backend.info().options_strike);
        assert_eq!(Some("call".to_string()), backend.info().options_right);
        assert_eq!(
            "qqq-650c",
            app.options_backend("QQQ-261225-650-C")
                .expect("public symbol lookup")
                .id
        );
        assert_eq!(
            "qqq-650c",
            app.backend("QQQ-261225-650-C")
                .expect("generic public symbol lookup")
                .id
        );
        assert!(
            app.options_backend_by_symbol("QQQ-261225-640-C")
                .await
                .is_err(),
            "a catalog-backed target must not probe the ledger for another strike"
        );
    }

    #[test]
    fn dynamic_targets_reload_atomically_and_reject_duplicates() {
        let app = DemoApp::new(vec![target("spot", Product::Spot, 1, "127.0.0.1:24401")]);
        app.reload_targets(vec![
            target("spot", Product::Spot, 1, "127.0.0.1:24401"),
            target("qqq-261214-650-c", Product::Options, 2, "127.0.0.1:24402"),
        ])
        .unwrap();
        assert_eq!(app.targets().len(), 2);
        assert!(app.backend("qqq-261214-650-c").is_ok());

        // A malformed dynamic file is rejected before the swap: the old set
        // keeps serving requests.
        assert!(
            app.reload_targets(vec![
                target("dup", Product::Options, 2, "127.0.0.1:24402"),
                target("dup", Product::Options, 2, "127.0.0.1:24403"),
            ])
            .is_err()
        );
        assert_eq!(app.targets().len(), 2);
        assert!(app.backend("qqq-261214-650-c").is_ok());
        assert!(app.backend("dup").is_err());
    }

    #[test]
    fn each_backend_labels_its_orders_and_remembers_leverage() {
        let spot = EngineBackend::new(target("spot", Product::Spot, 1, "127.0.0.1:24401"));
        let perpetual = EngineBackend::new(target(
            "perpetual",
            Product::Perpetual,
            1,
            "127.0.0.1:24402",
        ));
        let symbol = SymbolConfig::default();
        let mut resting = order(OrderSide::Buy, 100, 1, 7);
        resting.maker_fee_rate = "0.002".parse().unwrap();
        resting.taker_fee_rate = "0.002".parse().unwrap();

        let spot_entries = spot.desk_orders(std::slice::from_ref(&resting), &symbol);
        assert_eq!(Product::Spot, spot_entries[0].product);
        assert_eq!(None, spot_entries[0].leverage);
        assert!(spot_entries[0].economics.is_some());

        perpetual.remember_leverage(Some(7), 10);
        let perp_symbol = SymbolConfig::default().with_fee_asset_policy(FeeAssetPolicy::Quote);
        let perp_entries = perpetual.desk_orders(std::slice::from_ref(&resting), &perp_symbol);
        assert_eq!(Product::Perpetual, perp_entries[0].product);
        assert_eq!(Some(10), perp_entries[0].leverage);
        assert_eq!(
            "10.2",
            perp_entries[0]
                .economics
                .as_ref()
                .unwrap()
                .freeze
                .amount
                .to_string()
        );

        // A sequence placed before a demo restart has no remembered leverage.
        let unknown = order(OrderSide::Buy, 100, 1, 8);
        let entries = perpetual.desk_orders(std::slice::from_ref(&unknown), &perp_symbol);
        assert_eq!(None, entries[0].leverage);
        assert!(entries[0].economics.is_none());
    }

    #[test]
    fn validate_product_guards_perpetual_leverage_and_policy() {
        let quote_symbol = SymbolConfig::default().with_fee_asset_policy(FeeAssetPolicy::Quote);
        let cash_symbol = SymbolConfig::default().with_fee_asset_policy(FeeAssetPolicy::Received);

        // Spot ignores the leverage and the fee policy entirely.
        assert!(validate_product(&cash_symbol, Product::Spot, 0).is_ok());
        assert!(validate_product(&cash_symbol, Product::Spot, 999).is_ok());

        assert!(validate_product(&quote_symbol, Product::Perpetual, 1).is_ok());
        assert!(validate_product(&quote_symbol, Product::Perpetual, 100).is_ok());
        assert_eq!(
            "leverage must be between 1 and 100",
            validate_product(&quote_symbol, Product::Perpetual, 0)
                .unwrap_err()
                .message
        );
        assert_eq!(
            PERPETUAL_POLICY_HINT,
            validate_product(&cash_symbol, Product::Perpetual, 10)
                .unwrap_err()
                .message
        );
    }

    #[test]
    fn leverage_metadata_moves_with_an_amend_and_ignores_spot() {
        // The spot backend never records leverage, even if a client sends it.
        let spot = EngineBackend::new(target("spot", Product::Spot, 1, "127.0.0.1:24401"));
        spot.remember_leverage(Some(7), 25);
        assert_eq!(None, spot.take_leverage(7));

        // The perpetual backend keys leverage by sequence: `take` removes it
        // (the amend path), and `restore` re-inserts it under the sequence the
        // engine assigned, so the tag survives a priority-losing amendment.
        let perpetual = EngineBackend::new(target(
            "perpetual",
            Product::Perpetual,
            1,
            "127.0.0.1:24402",
        ));
        perpetual.remember_leverage(Some(7), 25);
        let moved = perpetual.take_leverage(7);
        assert_eq!(Some(25), moved);
        assert_eq!(None, perpetual.take_leverage(7));
        perpetual.restore_leverage(9, moved.unwrap());
        assert_eq!(Some(25), perpetual.take_leverage(9));
    }

    #[test]
    fn amend_failure_keeps_the_leverage_tag_on_the_resting_order() {
        let perpetual = EngineBackend::new(target(
            "perpetual",
            Product::Perpetual,
            1,
            "127.0.0.1:24402",
        ));
        perpetual.remember_leverage(Some(7), 25);

        // A transport/timeout failure returns from `amend` before the tag is
        // touched; the order is still resting under the old sequence.
        let failed = perpetual.finish_amend(7, None, Err(ApiError::unavailable("timeout")));
        assert!(failed.is_err());
        assert_eq!(Some(25), perpetual.take_leverage(7));

        // A completed write moves the tag to the identity in the `Amended`
        // event (or keeps the old one when the engine rejected the amend).
        perpetual.remember_leverage(Some(8), 10);
        let ok = OrderResult {
            schema_version: SCHEMA_VERSION,
            target: "perpetual".to_string(),
            product: Product::Perpetual,
            sequence: Some(9),
            log_index: 3,
            events: vec![amended_event(8, 9)],
            events_truncated: false,
            error: None,
            intent_id: None,
            state: None,
            status: "NEW".to_string(),
            client_order_id: None,
            price: None,
            orig_qty: None,
            executed_qty: None,
        };
        let amended = amended_sequence(&ok, 8);
        assert_eq!(Some(9), amended);
        let returned = perpetual.finish_amend(8, amended, Ok(ok)).unwrap();
        assert_eq!(Some(9), returned.sequence);
        assert_eq!(None, perpetual.take_leverage(8));
        assert_eq!(Some(10), perpetual.take_leverage(9));
    }

    #[test]
    fn a_same_price_amend_keeps_the_resting_sequence() {
        // The engine assigns the amend request its own sequence (here 2,859,949)
        // but keeps the resting order at 2,859,947 when the price is unchanged
        // and the open volume only shrinks. Binding the request sequence would
        // make every later fill reference an unknown order.
        let result = OrderResult {
            schema_version: SCHEMA_VERSION,
            target: "gbpusd".to_string(),
            product: Product::Spot,
            sequence: Some(2_859_949),
            log_index: 6_350_823,
            events: vec![amended_event(2_859_947, 2_859_947)],
            events_truncated: false,
            error: None,
            intent_id: None,
            state: None,
            status: "NEW".to_string(),
            client_order_id: None,
            price: None,
            orig_qty: None,
            executed_qty: None,
        };
        assert_eq!(Some(2_859_947), amended_sequence(&result, 2_859_947));

        // A price change re-inserts the order under a new sequence.
        let moved = OrderResult {
            schema_version: SCHEMA_VERSION,
            target: "gbpusd".to_string(),
            product: Product::Spot,
            sequence: Some(11),
            log_index: 4,
            events: vec![amended_event(10, 11)],
            events_truncated: false,
            error: None,
            intent_id: None,
            state: None,
            status: "NEW".to_string(),
            client_order_id: None,
            price: None,
            orig_qty: None,
            executed_qty: None,
        };
        assert_eq!(Some(11), amended_sequence(&moved, 10));
    }

    #[tokio::test]
    async fn batch_rejects_duplicate_client_ids_before_reserving() {
        let mut spec = target("eurusd", Product::Spot, 1, "127.0.0.1:21001");
        spec.ledger_addr = Some("127.0.0.1:1".to_string());
        spec.ledger_target = Some(12);
        let backend = EngineBackend::new(spec);
        let ticket = || {
            serde_json::from_str::<PlaceTicket>(
                r#"{"side":"Buy","user_id":1,"target":"eurusd","type":"Limit",
                    "price":"0.5","volume":"1","client_order_id":"same"}"#,
            )
            .unwrap()
        };
        let error = match backend.place_batch(vec![ticket(), ticket()]).await {
            Err(error) => error,
            Ok(_) => panic!("expected a duplicate client_order_id rejection"),
        };
        assert_eq!("duplicate client_order_id in batch", error.message);
    }

    #[test]
    fn terminal_without_fill_distinguishes_cancels_from_partial_fills() {
        let cancelled = kind_event(MatchEventKind::Cancelled, 7);
        assert_eq!(
            Some(MatchEventKind::Cancelled),
            terminal_without_fill(&[cancelled], 7)
        );
        assert_eq!(None, terminal_without_fill(&[cancelled], 8));

        let expired = kind_event(MatchEventKind::Expired, 7);
        assert_eq!(
            Some(MatchEventKind::Expired),
            terminal_without_fill(&[expired], 7)
        );

        let fill = kind_event(MatchEventKind::Fill, 7);
        assert_eq!(None, terminal_without_fill(&[fill, cancelled], 7));
    }

    #[test]
    fn perpetual_ticket_leverage_is_optional_and_must_be_an_integer() {
        let optional: PlaceTicket = serde_json::from_str(
            r#"{"side":"Buy","user_id":1,"target":"perpetual","type":"Limit","volume":"1","price":"100"}"#,
        )
        .unwrap();
        assert_eq!("perpetual", optional.target);
        assert_eq!(None, optional.leverage);

        // An out-of-range integer still deserializes; `validate_product`
        // rejects it before any write is proposed.
        let zero: PlaceTicket = serde_json::from_str(
            r#"{"side":"Buy","user_id":1,"target":"perpetual","leverage":0,"type":"Limit","volume":"1","price":"100"}"#,
        )
        .unwrap();
        assert_eq!(Some(0), zero.leverage);

        // A fractional leverage is a malformed ticket, not a rounded one.
        assert!(serde_json::from_str::<PlaceTicket>(
            r#"{"side":"Buy","target":"perpetual","leverage":10.5,"type":"Limit","volume":"1","price":"100"}"#
        )
        .is_err());
    }

    #[test]
    fn freeze_state_aggregates_orders_and_stops_by_asset() {
        let symbol = SymbolConfig::default();
        let buy = order(OrderSide::Buy, 100, 2, 1);
        let sell = order(OrderSide::Sell, 100, 1, 2);
        let orders = vec![DeskOrder {
            order: buy,
            product: Product::Spot,
            leverage: None,
            economics: spot_economics(&buy, &symbol),
        }];
        let stops = vec![DeskOrder {
            order: sell,
            product: Product::Spot,
            leverage: None,
            economics: spot_economics(&sell, &symbol),
        }];
        let freeze = freeze_state(&orders, &stops);
        assert_eq!(2, freeze.estimated);
        assert_eq!(0, freeze.unestimated);
        assert_eq!(1, freeze.orders.len());
        assert_eq!("USDT", freeze.orders[0].asset);
        assert_eq!("200", freeze.orders[0].amount.to_string());
        assert_eq!(1, freeze.stops.len());
        assert_eq!("BTC", freeze.stops[0].asset);
        assert_eq!(2, freeze.total.len());
        assert_eq!("BTC", freeze.total[0].asset);
        assert_eq!("USDT", freeze.total[1].asset);
    }

    #[test]
    fn depth_is_best_first_and_aggregated() {
        let orders = vec![
            order(OrderSide::Buy, 100, 2, 1),
            order(OrderSide::Buy, 100, 3, 2),
            order(OrderSide::Buy, 99, 4, 3),
            order(OrderSide::Sell, 101, 5, 4),
            order(OrderSide::Sell, 102, 6, 5),
        ];
        let bids = depth_from_orders(&orders, OrderSide::Buy, 10);
        assert_eq!(2, bids.len());
        assert_eq!(Fixed::from_units(100), bids[0].price);
        assert_eq!(Fixed::from_units(5), bids[0].volume);
        assert_eq!(2, bids[0].orders);
        assert_eq!(Fixed::from_units(99), bids[1].price);

        let asks = depth_from_orders(&orders, OrderSide::Sell, 10);
        assert_eq!(Fixed::from_units(101), asks[0].price);
        assert_eq!(Fixed::from_units(5), asks[0].volume);
    }
    #[test]
    fn delivery_target_validation_requires_ledger_contract_and_no_foreign_fields() {
        let mut delivery = target("btcusd-261225", Product::Delivery, 1, "127.0.0.1:21001");
        assert!(validate_delivery_target(&delivery).is_err());
        delivery.delivery_ledger_addr = Some("http://127.0.0.1:7500".to_string());
        assert!(validate_delivery_target(&delivery).is_err());
        delivery.delivery_contract = Some(1);
        validate_delivery_target(&delivery).unwrap();

        let mut empty_addr = delivery.clone();
        empty_addr.delivery_ledger_addr = Some("   ".to_string());
        assert!(validate_delivery_target(&empty_addr).is_err());
        let mut zero_contract = delivery.clone();
        zero_contract.delivery_contract = Some(0);
        assert!(validate_delivery_target(&zero_contract).is_err());
        let mut with_spot = delivery.clone();
        with_spot.ledger_addr = Some("http://127.0.0.1:7000".to_string());
        assert!(validate_delivery_target(&with_spot).is_err());
        let mut with_perp = delivery.clone();
        with_perp.perp_ledger_addr = Some("http://127.0.0.1:7200".to_string());
        assert!(validate_delivery_target(&with_perp).is_err());
        let mut with_options = delivery.clone();
        with_options.options_ledger_addr = Some("http://127.0.0.1:7400".to_string());
        assert!(validate_delivery_target(&with_options).is_err());

        let mut spot = target("btcusdt", Product::Spot, 1, "127.0.0.1:21001");
        validate_delivery_target(&spot).unwrap();
        spot.delivery_ledger_addr = Some("http://127.0.0.1:7500".to_string());
        assert!(validate_delivery_target(&spot).is_err());
    }

    #[test]
    fn delivery_trading_status_tracks_contract_lifecycle() {
        use matchengine_delivery_ledger::types::DeliveryContractStatus;
        assert_eq!(
            "TRADING",
            delivery_trading_status(Some(DeliveryContractStatus::Trading), "", 0, None, None, 1)
        );
        assert_eq!(
            "CLOSE_ONLY",
            delivery_trading_status(
                Some(DeliveryContractStatus::CloseOnly),
                "",
                0,
                None,
                None,
                1
            )
        );
        assert_eq!(
            "HALTED",
            delivery_trading_status(
                Some(DeliveryContractStatus::ExpiryHalt),
                "",
                0,
                None,
                None,
                1
            )
        );
        assert_eq!(
            "SETTLING",
            delivery_trading_status(Some(DeliveryContractStatus::Settling), "", 0, None, None, 1)
        );
        assert_eq!(
            "EXPIRED",
            delivery_trading_status(Some(DeliveryContractStatus::Settled), "", 0, None, None, 1)
        );
        assert_eq!(
            "CLOSE_ONLY",
            delivery_trading_status(None, "", 1_000, Some(500), None, 600)
        );
        assert_eq!(
            "EXPIRED",
            delivery_trading_status(None, "", 1_000, Some(500), None, 1_000)
        );
    }

    fn market_hours_ticket() -> PlaceTicket {
        PlaceTicket {
            side: OrderSide::Buy,
            user_id: 7,
            target: "spyiusd".to_string(),
            leverage: None,
            order_type: OrderType::Limit,
            tif: "GTC".to_string(),
            price: Some(Fixed::from_units(50)),
            volume: Fixed::from_units(1),
            volume_unit: VolumeUnit::Base,
            post_only: false,
            reduce_only: false,
            stop_price: None,
            display_volume: None,
            expiry_ms: None,
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            client_order_id: Some("closed-market".to_string()),
            wait_ms: None,
        }
    }

    fn all_week_market_hours(holidays: Vec<String>) -> MarketHoursSpec {
        MarketHoursSpec {
            timezone: "UTC".to_string(),
            weekdays: ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
                .into_iter()
                .map(str::to_string)
                .collect(),
            open_time: "00:00".to_string(),
            close_time: "24:00".to_string(),
            holidays,
            early_closes: Vec::new(),
        }
    }

    #[tokio::test]
    async fn closed_market_hours_report_closed_and_block_place_batch_and_amend() {
        let now = now_ms();
        let today = crate::market_hours::utc_date_string(now);
        let tomorrow = crate::market_hours::utc_date_string(now + 86_400_000);
        let mut target = target("spyiusd", Product::Spot, 1, "127.0.0.1:1");
        target.phase = "trading".to_string();
        target.market_hours = Some(all_week_market_hours(vec![today, tomorrow]));
        let app = DemoApp::new(vec![target]);

        let spot = app.backends().spot.expect("spot backend");
        assert_eq!("closed", spot.phase);
        assert_eq!("CLOSED", spot.trading_status);
        let hours = spot.market_hours.expect("market hours view");
        assert_eq!("closed", hours.status);
        assert_eq!("holiday", hours.session_phase);
        assert!(hours.next_open_ts > now);

        let Err(error) = app.place(market_hours_ticket()).await else {
            panic!("closed market accepted a place");
        };
        assert_eq!("target_closed", error.kind);
        assert!(
            error.message.contains("market is closed"),
            "{}",
            error.message
        );

        let Err(error) = app
            .place_batch(PlaceBatchTicket {
                orders: vec![market_hours_ticket()],
            })
            .await
        else {
            panic!("closed market accepted a place batch");
        };
        assert_eq!("target_closed", error.kind);

        let Err(error) = app
            .amend(AmendTicket {
                user_id: 7,
                target: "spyiusd".to_string(),
                side: OrderSide::Buy,
                price: Fixed::from_units(50),
                sequence: 1,
                new_price: Some(Fixed::from_units(51)),
                new_volume: None,
                wait_ms: None,
            })
            .await
        else {
            panic!("closed market accepted an amend");
        };
        assert_eq!("target_closed", error.kind);
    }

    #[tokio::test]
    async fn open_market_hours_keep_the_target_trading() {
        let mut target = target("spyiusd", Product::Spot, 1, "127.0.0.1:1");
        target.phase = "trading".to_string();
        target.market_hours = Some(all_week_market_hours(Vec::new()));
        let app = DemoApp::new(vec![target]);
        let spot = app.backends().spot.expect("spot backend");
        assert_eq!("trading", spot.phase);
        assert_eq!("TRADING", spot.trading_status);
        let hours = spot.market_hours.expect("market hours view");
        assert_eq!("open", hours.status);
        assert_eq!("regular", hours.session_phase);
        assert!(hours.next_close_ts > now_ms());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn symbol_config_cache_reads_once_until_ttl_or_configure() {
        use matchengine_raft::StorageConfig;
        use matchengine_raft::build_match_engine_node;
        use matchengine_raft::default_raft_config;
        use openraft::async_runtime::WatchReceiver;
        use std::collections::BTreeMap;

        let addr = "127.0.0.1:24992";
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "matchengine-order-symbol-cache-{}-{nanos}",
            std::process::id()
        ));
        let storage = StorageConfig::new(&dir).with_instance_prefix("order-symbol-cache");
        let node = build_match_engine_node(1, addr.to_string(), default_raft_config(), storage)
            .await
            .unwrap();
        node.raft
            .initialize(BTreeMap::from([(1, openraft::BasicNode::new(addr))]))
            .await
            .unwrap();
        for _ in 0..200 {
            if node.raft.metrics().borrow_watched().current_leader == Some(1) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let backend = EngineBackend::new_with_config(
            target("spot", Product::Spot, 1, addr),
            OrderEntryMode::Inline,
            Duration::ZERO,
        );
        let first = backend.symbol_config().await.unwrap();
        let updated = SymbolConfig::new(0, 2, 2).unwrap();
        assert_ne!(first, updated);
        backend
            .write_raw(MatchEngineRequest::ConfigureSymbol {
                config: updated.clone(),
            })
            .await
            .unwrap();
        assert_eq!(updated, backend.symbol_config().await.unwrap());
        node.shutdown().await.unwrap();
        // A valid cache entry serves the configured symbol after the engine
        // is gone; expiry must force a read and fail closed.
        assert_eq!(updated, backend.symbol_config().await.unwrap());
        tokio::time::sleep(SYMBOL_CONFIG_CACHE_TTL + Duration::from_millis(20)).await;
        assert!(backend.symbol_config().await.is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
