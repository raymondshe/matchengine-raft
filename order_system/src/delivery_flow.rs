//! Delivery-ledger integration for the BFF.
//!
//! Inverse COIN-M delivery futures use the separate `delivery_ledger`
//! crate's Raft group (wire/snapshot v1). The BFF reserves base-coin collateral
//! via `PlaceDeliveryIntent` before any engine write; the delivery ledger owns
//! collateral, isolated inverse margin/PnL, outbox dispatch and expiry
//! settlement. Read paths are projected onto the existing perp-shaped
//! `PositionView` / `ConditionalOrderView` / `PerpStateView` response shapes so
//! the desk and terminal can reuse their derivative UI without a second schema.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use actix_web::http::StatusCode;
use serde_json::Value;

use matchengine_delivery_ledger::client::ClientError as DeliveryClientError;
use matchengine_delivery_ledger::client::DeliveryLedgerClient;
use matchengine_delivery_ledger::types::AccountView as DeliveryAccountView;
use matchengine_delivery_ledger::types::BridgeDirection as DeliveryBridgeDirection;
use matchengine_delivery_ledger::types::BridgeState as DeliveryBridgeState;
use matchengine_delivery_ledger::types::BridgeTransfer as DeliveryBridgeTransfer;
use matchengine_delivery_ledger::types::BridgeTransferView as DeliveryBridgeTransferView;
use matchengine_delivery_ledger::types::ConditionalOrderView as DeliveryConditionalOrderView;
use matchengine_delivery_ledger::types::ConditionalState as DeliveryConditionalState;
use matchengine_delivery_ledger::types::ContractRiskView as DeliveryContractRiskView;
use matchengine_delivery_ledger::types::ContractSpec;
use matchengine_delivery_ledger::types::DeliveryCommand;
use matchengine_delivery_ledger::types::DeliveryContractStatus;
use matchengine_delivery_ledger::types::DeliveryErrorCode;
use matchengine_delivery_ledger::types::DeliveryOutcome;
use matchengine_delivery_ledger::types::DeliveryResponse;
use matchengine_delivery_ledger::types::InsuranceFund as DeliveryInsuranceFund;
use matchengine_delivery_ledger::types::MarkPoint as DeliveryMarkPoint;
use matchengine_delivery_ledger::types::OrderIntent as DeliveryOrderIntent;
use matchengine_delivery_ledger::types::OrderSide as DeliveryOrderSide;
use matchengine_delivery_ledger::types::OrderState as DeliveryOrderState;
use matchengine_delivery_ledger::types::OrderView as DeliveryOrderView;
use matchengine_delivery_ledger::types::OutboxKind as DeliveryOutboxKind;
use matchengine_delivery_ledger::types::OutboxState as DeliveryOutboxState;
use matchengine_delivery_ledger::types::PendingAmend as DeliveryPendingAmend;
use matchengine_delivery_ledger::types::Position as DeliveryPosition;
use matchengine_delivery_ledger::types::PositionRisk as DeliveryPositionRisk;
use matchengine_delivery_ledger::types::PositionState as DeliveryPositionState;
use matchengine_delivery_ledger::types::PositionView as DeliveryPositionView;
use matchengine_delivery_ledger::types::TriggerKind as DeliveryTriggerKind;
use matchengine_delivery_ledger::types::TriggerSource as DeliveryTriggerSource;
use matchengine_delivery_ledger::types::UserStateView as DeliveryUserStateView;
use matchengine_delivery_ledger::types::WaitOrder as DeliveryWaitOrder;
use matchengine_perp_ledger::types as perp_types;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;

use crate::freeze::OrderEconomics;
use crate::routing::RoutedClient;
use crate::routing::ShardEndpoint;
use crate::state::ApiError;

/// Reject an order that cannot satisfy the delivery contract's precision
/// rules before it reserves base-coin margin or creates a durable intent.
pub(crate) fn validate_order_shape(spec: &ContractSpec, order: &Order) -> Result<(), ApiError> {
    if order.volume <= Fixed::ZERO {
        return Err(ApiError::bad_request("delivery volume must be positive"));
    }
    if order.volume < spec.qty_step {
        return Err(ApiError::bad_request(format!(
            "delivery volume {} is below the {} minimum quantity step",
            order.volume, spec.qty_step
        )));
    }
    if !order.volume.is_multiple_of(spec.qty_step) {
        return Err(ApiError::bad_request(format!(
            "delivery volume {} must be a multiple of the {} quantity step",
            order.volume, spec.qty_step
        )));
    }
    if spec.min_order > Fixed::ZERO && order.volume < spec.min_order {
        return Err(ApiError::bad_request(format!(
            "delivery volume {} is below the {} minimum order",
            order.volume, spec.min_order
        )));
    }
    if spec.max_order > Fixed::ZERO && order.volume > spec.max_order {
        return Err(ApiError::bad_request(format!(
            "delivery volume {} exceeds the {} maximum order",
            order.volume, spec.max_order
        )));
    }
    if order.price > Fixed::ZERO && !order.price.is_multiple_of(spec.price_tick) {
        return Err(ApiError::bad_request(format!(
            "delivery price {} must be a multiple of the {} price tick",
            order.price, spec.price_tick
        )));
    }
    Ok(())
}

/// Compute the minimum base-coin hold (margin + worst-case fee reserve) the
/// delivery ledger requires for `contracts` at `price`. Reduce-only holds only
/// the fee reserve; the ledger itself requires no margin for reduce-only.
fn required_hold(
    spec: &ContractSpec,
    contracts: Fixed,
    price: Fixed,
    leverage: u32,
    reduce_only: bool,
) -> Option<Fixed> {
    if contracts <= Fixed::ZERO
        || price <= Fixed::ZERO
        || leverage == 0
        || leverage > spec.max_leverage
    {
        return None;
    }
    let margin = if reduce_only {
        Fixed::ZERO
    } else {
        spec.initial_margin(contracts, price, leverage)?
    };
    let rate = spec
        .maker_fee_rate
        .max(spec.taker_fee_rate)
        .max(Fixed::ZERO);
    let fee = matchengine_delivery_ledger::math::fee_base(
        contracts,
        spec.contract_multiplier,
        price,
        rate,
    )?;
    Some(margin.saturating_add(fee))
}

/// Size the amended remaining hold from the live reserve when available. The
/// ledger still validates the required initial-margin floor and rejects a
/// zero hold, so the result is always positive.
pub(crate) fn amended_hold_amount(
    spec: &ContractSpec,
    intent: &DeliveryOrderIntent,
    new_price: Fixed,
    new_open_volume: Fixed,
    remaining_hold: Option<Fixed>,
) -> Option<Fixed> {
    let new_required = required_hold(
        spec,
        new_open_volume,
        new_price,
        intent.leverage,
        intent.reduce_only,
    )?;
    let current_required = required_hold(
        spec,
        intent.open_volume(),
        intent.price,
        intent.leverage,
        intent.reduce_only,
    );
    let scaled = match (remaining_hold, current_required) {
        (Some(remaining), Some(current)) if remaining > Fixed::ZERO && current > Fixed::ZERO => {
            let scale = remaining.checked_div(current)?;
            new_required.checked_mul(scale)
        }
        _ => None,
    };
    let hold = scaled.unwrap_or(new_required).max(new_required);
    Some(hold.max(Fixed::from_raw(1)))
}

/// One flexible delivery mark observation parsed from either the perp-shaped
/// `MarkView` JSON or a compact delivery mark payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryMarkView {
    pub contract: u32,
    pub epoch: u64,
    pub mark: Fixed,
    pub index: Fixed,
    pub timestamp_ms: u64,
    pub healthy: bool,
    pub reason: String,
    pub sources: Vec<String>,
    /// The mark publisher runs in live mode; mock-only provenance is invalid.
    pub live: bool,
}

impl DeliveryMarkView {
    pub fn fresh_at(&self, now_ms: u64, max_age_ms: u64) -> bool {
        self.healthy && now_ms.saturating_sub(self.timestamp_ms) <= max_age_ms
    }

    /// True when at least one named source is a non-mock venue.
    pub fn has_live_source(&self) -> bool {
        self.sources.iter().any(|source| {
            let source = source.trim();
            !source.is_empty() && !source.eq_ignore_ascii_case("mock")
        })
    }

    /// Normalized JSON view compatible with the perp mark surface; includes
    /// camelCase and snake_case timestamp aliases for clients.
    pub fn to_json(&self, raw: Option<&Value>) -> Value {
        let mut object = raw.and_then(Value::as_object).cloned().unwrap_or_default();
        object.insert("contract".to_string(), Value::from(self.contract));
        object.insert("instrument".to_string(), Value::from(self.contract));
        object.insert("epoch".to_string(), Value::from(self.epoch));
        object.insert(
            "mark".to_string(),
            serde_json::to_value(self.mark).unwrap_or(Value::Null),
        );
        object.insert(
            "index".to_string(),
            serde_json::to_value(self.index).unwrap_or(Value::Null),
        );
        object.insert("timestampMs".to_string(), Value::from(self.timestamp_ms));
        object.insert("timestamp_ms".to_string(), Value::from(self.timestamp_ms));
        object.insert("healthy".to_string(), Value::from(self.healthy));
        object.insert("reason".to_string(), Value::from(self.reason.clone()));
        object.insert(
            "sources".to_string(),
            Value::Array(
                self.sources
                    .iter()
                    .map(|source| Value::String(source.clone()))
                    .collect(),
            ),
        );
        object.insert("live".to_string(), Value::from(self.live));
        Value::Object(object)
    }
}

fn parse_fixed(value: Option<&Value>) -> Option<Fixed> {
    let value = value?;
    if value.is_null() {
        return None;
    }
    serde_json::from_value::<Fixed>(value.clone()).ok()
}

fn parse_u64(value: Option<&Value>) -> Option<u64> {
    let value = value?;
    match value {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn parse_bool(value: Option<&Value>) -> Option<bool> {
    let value = value?;
    match value {
        Value::Bool(value) => Some(*value),
        Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "healthy" | "ok" => Some(true),
            "false" | "0" | "no" | "unhealthy" => Some(false),
            _ => None,
        },
        Value::Number(number) => number.as_u64().map(|value| value != 0),
        _ => None,
    }
}

fn first_field<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|key| value.get(*key))
}

fn parse_delivery_mark(value: Value, contract: u32) -> Result<DeliveryMarkView, ApiError> {
    let mark = parse_fixed(first_field(
        &value,
        &["mark", "markPrice", "mark_price", "price"],
    ))
    .ok_or_else(|| ApiError::decode("decode delivery mark response: missing mark"))?;
    let index =
        parse_fixed(first_field(&value, &["index", "indexPrice", "index_price"])).unwrap_or(mark);
    let timestamp_ms = parse_u64(first_field(
        &value,
        &[
            "timestampMs",
            "timestamp_ms",
            "timestamp",
            "ts",
            "time",
            "updatedAt",
            "updated_at",
        ],
    ))
    .unwrap_or(0);
    let healthy =
        parse_bool(first_field(&value, &["healthy", "isHealthy", "is_healthy"])).unwrap_or(true);
    let live = parse_bool(first_field(&value, &["live", "isLive", "is_live"])).unwrap_or(false);
    let reason = value
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let epoch = parse_u64(first_field(&value, &["epoch", "markEpoch", "mark_epoch"])).unwrap_or(0);
    let sources = value
        .get("sources")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let observed_contract = parse_u64(first_field(
        &value,
        &["instrument", "contract", "contractId", "contract_id"],
    ))
    .and_then(|value| u32::try_from(value).ok())
    .unwrap_or(contract);
    Ok(DeliveryMarkView {
        contract: if contract == 0 {
            observed_contract
        } else {
            contract
        },
        epoch,
        mark,
        index,
        timestamp_ms,
        healthy,
        reason,
        sources,
        live,
    })
}

/// HTTP client for the off-ledger delivery mark publisher. It accepts the
/// perp `MarkView` JSON as well as a compact delivery mark document.
/// Cache window for a successful mark HTTP read. `guard_order` rechecks
/// health, freshness, positive mark, provenance and deviation on every order
/// with the current clock; HTTP errors and 404s are not cached, and the ledger
/// repeats the authoritative contract/mark gate on reservation.
const MARK_CACHE_TTL: Duration = Duration::from_millis(50);

pub struct MarkClient {
    base: String,
    http: reqwest::Client,
    cache: tokio::sync::Mutex<Option<(u32, Instant, Value)>>,
}

impl MarkClient {
    pub fn new(addr: &str) -> Result<Self, ApiError> {
        let base = if addr.starts_with("http://") || addr.starts_with("https://") {
            addr.trim_end_matches('/').to_string()
        } else {
            format!("http://{}", addr.trim_end_matches('/'))
        };
        let http = reqwest::Client::builder()
            .timeout(Duration::from_millis(1_500))
            .build()
            .map_err(|error| ApiError::decode(format!("delivery mark client: {error}")))?;
        Ok(Self {
            base,
            http,
            cache: tokio::sync::Mutex::new(None),
        })
    }

    pub async fn raw_view(&self, contract: u32) -> Result<Option<Value>, ApiError> {
        let mut cache = self.cache.lock().await;
        if let Some((cached, fetched_at, raw)) = cache.as_ref()
            && *cached == contract
            && fetched_at.elapsed() < MARK_CACHE_TTL
        {
            return Ok(Some(raw.clone()));
        }
        *cache = None;
        let response = self
            .http
            .get(format!("{}/v1/mark/{contract}", self.base))
            .send()
            .await
            .map_err(|error| {
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "delivery_mark_unavailable",
                    format!("delivery mark service: {error}"),
                )
            })?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "delivery_mark_unavailable",
                format!("delivery mark service returned {}", response.status()),
            ));
        }
        let raw = response.json::<Value>().await.map_err(|error| {
            ApiError::decode(format!("decode delivery mark service response: {error}"))
        })?;
        *cache = Some((contract, Instant::now(), raw.clone()));
        Ok(Some(raw))
    }

    pub async fn view(&self, contract: u32) -> Result<Option<DeliveryMarkView>, ApiError> {
        let Some(raw) = self.raw_view(contract).await? else {
            return Ok(None);
        };
        parse_delivery_mark(raw, contract).map(Some)
    }
}

const USER_STATE_CACHE_TTL: Duration = Duration::from_millis(1_000);
const USER_STATE_CACHE_MAX_USERS: usize = 4_096;
/// Entry-path contract cache window for a Trading contract. Contract terms are
/// immutable once configured; non-Trading cached statuses refresh immediately
/// so a reopened contract is not rejected from stale state, and the ledger
/// repeats contract/status/hold gates authoritatively on reservation.
const CONTRACT_CACHE_TTL: Duration = Duration::from_millis(250);

pub struct DeliveryEnforcement {
    clients: RoutedClient<DeliveryLedgerClient>,
    mark: Option<MarkClient>,
    target: u64,
    contract_id: u32,
    engine_id: u64,
    next_id: AtomicU64,
    order_shards: std::sync::Mutex<HashMap<u128, usize>>,
    user_state_cache: tokio::sync::Mutex<HashMap<u64, (Instant, DeliveryUserStateView)>>,
    user_state_locks: tokio::sync::Mutex<HashMap<u64, Arc<tokio::sync::Mutex<()>>>>,
    /// Single-flight map for authoritative `/state` reads. Concurrent polls
    /// for one user share one ledger RPC instead of fanning out.
    user_state_flights: crate::poll::UserStateFlights<DeliveryUserStateView>,
    cached_status: std::sync::Mutex<Option<DeliveryContractStatus>>,
    /// Cached replicated contract specification and fetch time.
    contract_cache: tokio::sync::Mutex<Option<(Instant, ContractSpec)>>,
    /// Last accepted mark and observation timestamp for deviation gating.
    last_accepted_mark: std::sync::Mutex<Option<(Fixed, u64)>>,
}

type DeliverySubmitWaitItem = (usize, u128, Instant, Option<perp_types::OrderView>);
type DeliverySubmitWaitGroups = std::collections::BTreeMap<usize, Vec<DeliverySubmitWaitItem>>;

#[derive(Debug, Clone, Copy)]
pub struct DeliveryIntent {
    pub order_id: u128,
    pub state: DeliveryOrderState,
}

/// One validated delivery placement waiting for its ledger reservation.
#[derive(Debug, Clone)]
pub struct DeliveryPlaceRequest {
    pub user: u64,
    pub client_order_id: Option<String>,
    pub order: Order,
    pub economics: OrderEconomics,
    pub leverage: u32,
    pub reduce_only: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct DeliveryConditionalIntent {
    pub order_id: u128,
    pub state: DeliveryConditionalState,
}

impl DeliveryEnforcement {
    pub fn new(
        addr: &str,
        mark_addr: Option<&str>,
        target: u64,
        contract: u32,
        engine_id: u64,
    ) -> Result<Self, ApiError> {
        let client = crate::grpc_runtime::enter(|| DeliveryLedgerClient::connect_lazy_uri(addr))
            .map_err(|error| ApiError::decode(format!("delivery ledger client: {error}")))?;
        let mark = mark_addr.map(MarkClient::new).transpose()?;
        Ok(Self::with_clients(
            RoutedClient::single(client),
            mark,
            target,
            contract,
            engine_id,
        ))
    }

    pub fn new_routed(
        shards: &[ShardEndpoint],
        mark_addr: Option<&str>,
        target: u64,
        contract: u32,
        engine_id: u64,
    ) -> Result<Self, ApiError> {
        let clients = RoutedClient::from_endpoints(shards, |addr| {
            crate::grpc_runtime::enter(|| DeliveryLedgerClient::connect_lazy_uri(addr))
                .map_err(|error| ApiError::decode(format!("delivery ledger client: {error}")))
        })?;
        let mark = mark_addr.map(MarkClient::new).transpose()?;
        Ok(Self::with_clients(
            clients, mark, target, contract, engine_id,
        ))
    }

    fn with_clients(
        clients: RoutedClient<DeliveryLedgerClient>,
        mark: Option<MarkClient>,
        target: u64,
        contract_id: u32,
        engine_id: u64,
    ) -> Self {
        Self {
            clients,
            mark,
            target,
            contract_id,
            engine_id,
            next_id: AtomicU64::new(1),
            order_shards: std::sync::Mutex::new(HashMap::new()),
            user_state_cache: tokio::sync::Mutex::new(HashMap::new()),
            user_state_locks: tokio::sync::Mutex::new(HashMap::new()),
            user_state_flights: crate::poll::new_user_state_flights(),
            cached_status: std::sync::Mutex::new(None),
            contract_cache: tokio::sync::Mutex::new(None),
            last_accepted_mark: std::sync::Mutex::new(None),
        }
    }

    pub fn contract_id(&self) -> u32 {
        self.contract_id
    }

    pub fn instrument_id(&self) -> u32 {
        self.contract_id
    }

    pub fn target(&self) -> u64 {
        self.target
    }

    /// Applied delivery-ledger sequence used to validate cached read bodies.
    pub(crate) async fn ledger_seq(&self) -> Result<u64, ApiError> {
        let stats = self
            .clients
            .primary()
            .read_json("stats")
            .await
            .map_err(delivery_client_error)?;
        stats.get("seq").and_then(Value::as_u64).ok_or_else(|| {
            ApiError::decode("delivery ledger stats did not carry an applied sequence")
        })
    }

    pub fn cached_status(&self) -> Option<DeliveryContractStatus> {
        *self
            .cached_status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn remember_contract_status(&self, status: DeliveryContractStatus) {
        *self
            .cached_status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(status);
    }

    fn remember_order(&self, order_id: u128, index: usize) {
        let mut cache = self
            .order_shards
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if cache.len() >= 16_384 {
            cache.clear();
        }
        cache.insert(order_id, index);
    }

    fn forget_order(&self, order_id: u128) {
        self.order_shards
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&order_id);
    }

    fn cached_order_shard(&self, order_id: u128) -> Option<usize> {
        self.order_shards
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&order_id)
            .copied()
    }

    /// Shard for an event-driven wait. Intents created or resolved on this BFF
    /// are already cached; only an unknown id pays the locate read.
    async fn wait_order_shard(&self, order_id: u128) -> Result<usize, ApiError> {
        if let Some(index) = self.cached_order_shard(order_id) {
            return Ok(index);
        }
        self.order_shard_or_primary(order_id).await
    }

    async fn locate_order_raw(
        &self,
        order_id: u128,
    ) -> Result<Option<(usize, DeliveryOrderView)>, ApiError> {
        if let Some(index) = self.cached_order_shard(order_id) {
            let view = self
                .clients
                .client_at(index)
                .order(order_id)
                .await
                .map_err(delivery_client_error)?;
            if let Some(view) = view {
                return Ok(Some((index, view)));
            }
            self.forget_order(order_id);
        }
        for (index, route) in self.clients.routes().iter().enumerate() {
            if self.cached_order_shard(order_id) == Some(index) {
                continue;
            }
            if let Some(view) = route
                .client
                .order(order_id)
                .await
                .map_err(delivery_client_error)?
            {
                self.remember_order(order_id, index);
                return Ok(Some((index, view)));
            }
        }
        Ok(None)
    }

    async fn locate_order(
        &self,
        order_id: u128,
    ) -> Result<Option<(usize, DeliveryOrderView)>, ApiError> {
        self.locate_order_raw(order_id).await
    }

    async fn order_shard_or_primary(&self, order_id: u128) -> Result<usize, ApiError> {
        if let Some(index) = self.cached_order_shard(order_id) {
            return Ok(index);
        }
        Ok(self
            .locate_order_raw(order_id)
            .await?
            .map_or(0, |(index, _)| index))
    }

    async fn locate_conditional(
        &self,
        order_id: u128,
    ) -> Result<Option<(usize, DeliveryConditionalOrderView)>, ApiError> {
        if let Some(index) = self.cached_order_shard(order_id) {
            let view = self
                .clients
                .client_at(index)
                .conditional(order_id)
                .await
                .map_err(delivery_client_error)?;
            if let Some(view) = view {
                return Ok(Some((index, view)));
            }
            self.forget_order(order_id);
        }
        for (index, route) in self.clients.routes().iter().enumerate() {
            if self.cached_order_shard(order_id) == Some(index) {
                continue;
            }
            if let Some(view) = route
                .client
                .conditional(order_id)
                .await
                .map_err(delivery_client_error)?
            {
                self.remember_order(order_id, index);
                return Ok(Some((index, view)));
            }
        }
        Ok(None)
    }

    async fn conditional_shard_or_primary(&self, order_id: u128) -> Result<usize, ApiError> {
        Ok(self
            .locate_conditional(order_id)
            .await?
            .map_or(0, |(index, _)| index))
    }

    /// Pre-trade risk gate for an inverse delivery order. Contract status
    /// gates new risk (`Trading` only) while allowing reduce-only orders in
    /// `Trading`/`CloseOnly`; expiry halt/settling/settled/delisted reject all
    /// phases. Reduce-only orders skip the mark gate so de-risking remains
    /// possible while the index is stale.
    pub async fn guard_order(
        &self,
        spec: &ContractSpec,
        order: &Order,
        reduce_only: bool,
    ) -> Result<(), ApiError> {
        let status = spec.status;
        let allowed = if reduce_only {
            status.accepts_reduction()
        } else {
            status.accepts_new_risk()
        };
        if !allowed {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "delivery_contract_not_trading",
                format!(
                    "delivery contract {} is {} and {}",
                    spec.contract_id,
                    status.as_str(),
                    if reduce_only {
                        "does not allow reducing orders"
                    } else {
                        "does not accept new risk"
                    }
                ),
            ));
        }
        if reduce_only {
            return Ok(());
        }
        let Some(mark) = self.mark.as_ref() else {
            return Ok(());
        };
        let Some(view) = mark.view(self.contract_id).await? else {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "delivery_mark_unavailable",
                "the delivery mark service has not published a mark yet",
            ));
        };
        if !view.healthy {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "delivery_mark_unhealthy",
                format!(
                    "delivery mark is unhealthy, new risk is halted: {}",
                    view.reason
                ),
            ));
        }
        if !view.fresh_at(now_ms(), spec.max_mark_age_ms) {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "delivery_mark_stale",
                format!(
                    "delivery mark is older than {} ms, new risk is halted",
                    spec.max_mark_age_ms
                ),
            ));
        }
        if view.mark <= Fixed::ZERO {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "delivery_mark_unhealthy",
                "delivery mark is not positive",
            ));
        }
        if view.live && !view.has_live_source() {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "delivery_mark_unhealthy",
                format!(
                    "delivery mark has no live source provenance (sources: {:?}); new risk is halted",
                    view.sources
                ),
            ));
        }
        self.accept_mark(spec, &view)?;
        if order.price > Fixed::ZERO {
            let deviation_bps =
                (order.price - view.mark).abs().raw().saturating_mul(10_000) / view.mark.raw();
            if deviation_bps > i128::from(spec.price_band_bps) {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "delivery_price_band",
                    format!(
                        "delivery limit price {} is {} bps from mark {}, outside the {} bps band",
                        order.price, deviation_bps, view.mark, spec.price_band_bps
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Enforce the contract's mark deviation limit against the last recent
    /// accepted mark and remember this mark once accepted. The ledger repeats
    /// the check against its replicated previous checkpoint on every checkpoint.
    fn accept_mark(&self, spec: &ContractSpec, view: &DeliveryMarkView) -> Result<(), ApiError> {
        let mut last = self
            .last_accepted_mark
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((previous, previous_timestamp_ms)) = *last
            && previous > Fixed::ZERO
            && view.mark > Fixed::ZERO
            && spec.max_mark_deviation_bps > 0
            && view.timestamp_ms.saturating_sub(previous_timestamp_ms)
                <= spec.max_mark_age_ms.saturating_mul(2)
        {
            let deviation_bps =
                (view.mark - previous).abs().raw().saturating_mul(10_000) / previous.raw();
            if deviation_bps > i128::from(spec.max_mark_deviation_bps) {
                return Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "delivery_mark_unhealthy",
                    format!(
                        "delivery mark {} deviates {} bps from the last accepted mark {}, outside the {} bps limit",
                        view.mark, deviation_bps, previous, spec.max_mark_deviation_bps
                    ),
                ));
            }
        }
        *last = Some((view.mark, view.timestamp_ms));
        Ok(())
    }

    /// Replicated delivery target close-only gate for the BFF phase overlay.
    pub async fn target_close_only(&self) -> Result<Option<bool>, tonic::Code> {
        let mut first = None;
        for route in self.clients.routes() {
            match route.client.target_status(self.target).await {
                Ok(Some(status)) => {
                    if status.close_only {
                        return Ok(Some(true));
                    }
                    if first.is_none() {
                        first = Some(false);
                    }
                }
                Ok(None) => {}
                Err(DeliveryClientError::Status(status)) => {
                    return Err(status.code());
                }
                Err(_) => return Err(tonic::Code::Unavailable),
            }
        }
        Ok(first)
    }

    pub async fn contract(&self) -> Result<Option<ContractSpec>, ApiError> {
        let mut cache = self.contract_cache.lock().await;
        if let Some((fetched_at, spec)) = cache.as_ref()
            && fetched_at.elapsed() < CONTRACT_CACHE_TTL
            && spec.status.accepts_new_risk()
        {
            return Ok(Some(spec.clone()));
        }
        let contract = self
            .clients
            .primary()
            .contract(self.contract_id)
            .await
            .map_err(delivery_client_error)?;
        if let Some(spec) = &contract {
            self.remember_contract_status(spec.status);
            *cache = Some((Instant::now(), spec.clone()));
        } else {
            *cache = None;
        }
        Ok(contract)
    }

    #[allow(dead_code)]
    pub async fn contract_risk(&self) -> Result<Option<DeliveryContractRiskView>, ApiError> {
        self.clients
            .primary()
            .contract_risk(self.contract_id)
            .await
            .map_err(delivery_client_error)
    }

    pub async fn settlement(
        &self,
    ) -> Result<Option<matchengine_delivery_ledger::types::DeliverySettlement>, ApiError> {
        self.clients
            .primary()
            .settlement(self.contract_id)
            .await
            .map_err(delivery_client_error)
    }

    pub async fn settlement_records(
        &self,
        limit: usize,
    ) -> Result<Vec<matchengine_delivery_ledger::types::DeliverySettlementRecord>, ApiError> {
        self.clients
            .primary()
            .settlement_records(self.contract_id, limit.clamp(1, 4096))
            .await
            .map_err(delivery_client_error)
    }

    /// Latest off-ledger mark observation, when a mark service is configured.
    #[allow(dead_code)]
    pub async fn mark_view(&self) -> Result<Option<DeliveryMarkView>, ApiError> {
        let Some(mark) = self.mark.as_ref() else {
            return Ok(None);
        };
        mark.view(self.contract_id).await
    }

    /// Mark JSON for the native `/delivery/v1/mark/{symbol}` proxy: prefer the
    /// live mark service, then fall back to the ledger's coarse checkpoint.
    pub async fn mark_json(&self) -> Result<Option<Value>, ApiError> {
        if let Some(mark) = self.mark.as_ref()
            && let Some(raw) = mark.raw_view(self.contract_id).await?
        {
            let view = parse_delivery_mark(raw.clone(), self.contract_id)?;
            return Ok(Some(view.to_json(Some(&raw))));
        }
        let point = self
            .clients
            .primary()
            .mark(self.contract_id)
            .await
            .map_err(delivery_client_error)?;
        Ok(point.map(|point| {
            DeliveryMarkView {
                contract: self.contract_id,
                epoch: 0,
                mark: point.mark,
                index: point.index,
                timestamp_ms: point.timestamp_ms,
                healthy: true,
                reason: "ledger checkpoint".to_string(),
                sources: Vec::new(),
                live: false,
            }
            .to_json(None)
        }))
    }

    /// Build the `PlaceDeliveryIntent` command without submitting it so a
    /// batch reserves every intent in one ledger `SubmitBatch` entry.
    #[allow(clippy::too_many_arguments)]
    fn build_place_command(
        &self,
        user: u64,
        client_order_id: Option<&str>,
        order: &Order,
        economics: &OrderEconomics,
        leverage: u32,
        reduce_only: bool,
    ) -> Result<(u128, DeliveryCommand), ApiError> {
        let hold_amount = economics.freeze.amount;
        if !reduce_only && hold_amount <= Fixed::ZERO {
            return Err(ApiError::bad_request(
                "delivery margin estimate must be positive",
            ));
        }
        let price = if order.price > Fixed::ZERO {
            order.price
        } else if economics.freeze.reference_price > Fixed::ZERO {
            economics.freeze.reference_price
        } else {
            return Err(ApiError::bad_request(
                "delivery placement needs a positive limit or protection price",
            ));
        };
        let order_id = self.new_order_id();
        let client_key = client_order_id.map_or(order_id, |client_order_id| {
            matchengine_delivery_ledger::client::client_key(user, self.target, client_order_id)
        });
        let command = if let Some(raw) = client_order_id.filter(|raw| !raw.is_empty()) {
            DeliveryCommand::PlaceDeliveryIntentWithClientOrderId {
                order_id,
                client_key,
                user,
                contract: self.contract_id,
                side: delivery_side(order.side),
                price,
                volume: order.volume,
                leverage,
                reduce_only,
                hold_id: order_id,
                hold_amount,
                client_order_id: raw.to_string(),
                engine_order: *order,
            }
        } else {
            DeliveryCommand::PlaceDeliveryIntent {
                order_id,
                client_key,
                user,
                contract: self.contract_id,
                side: delivery_side(order.side),
                price,
                volume: order.volume,
                leverage,
                reduce_only,
                hold_id: order_id,
                hold_amount,
                engine_order: *order,
            }
        };
        Ok((order_id, command))
    }

    fn intent_from_response(
        &self,
        response: DeliveryResponse,
        index: usize,
    ) -> Result<DeliveryIntent, ApiError> {
        match response.outcome {
            DeliveryOutcome::Intent {
                order_id, state, ..
            } => {
                self.remember_order(order_id, index);
                Ok(DeliveryIntent { order_id, state })
            }
            DeliveryOutcome::Rejected { code } => Err(delivery_error(code)),
            other => Err(ApiError::decode(format!(
                "unexpected delivery PlaceDeliveryIntent response: {other:?}"
            ))),
        }
    }

    /// Reserve every delivery intent in one ledger `SubmitBatch` per user
    /// shard, preserving request order in the per-item outcomes.
    pub async fn place_intents_batch(
        &self,
        requests: &[DeliveryPlaceRequest],
    ) -> Result<Vec<Result<DeliveryIntent, ApiError>>, ApiError> {
        let mut groups: std::collections::BTreeMap<usize, Vec<(usize, DeliveryCommand)>> =
            std::collections::BTreeMap::new();
        for (position, request) in requests.iter().enumerate() {
            let index = self.clients.index_for_user(request.user)?;
            let (_, command) = self.build_place_command(
                request.user,
                request.client_order_id.as_deref(),
                &request.order,
                &request.economics,
                request.leverage,
                request.reduce_only,
            )?;
            groups.entry(index).or_default().push((position, command));
        }
        let mut results: Vec<Option<Result<DeliveryIntent, ApiError>>> =
            (0..requests.len()).map(|_| None).collect();
        for (index, group) in groups {
            let commands: Vec<DeliveryCommand> =
                group.iter().map(|(_, command)| command.clone()).collect();
            let responses = self
                .clients
                .client_at(index)
                .submit_batch(&commands)
                .await
                .map_err(delivery_client_error)?;
            if responses.len() != group.len() {
                return Err(ApiError::decode(format!(
                    "delivery ledger batch returned {} responses for {} commands",
                    responses.len(),
                    group.len()
                )));
            }
            for ((position, _), response) in group.into_iter().zip(responses) {
                results[position] = Some(self.intent_from_response(response, index));
            }
        }
        Ok(results
            .into_iter()
            .map(|result| result.unwrap_or_else(|| Err(ApiError::decode("missing response"))))
            .collect())
    }

    /// Reserve base-coin isolated margin and create the durable delivery
    /// intent. Idempotent by `(user, target, client_order_id)`.
    #[allow(clippy::too_many_arguments)]
    pub async fn place_intent(
        &self,
        user: u64,
        client_order_id: Option<&str>,
        order: &Order,
        economics: &OrderEconomics,
        leverage: u32,
        reduce_only: bool,
    ) -> Result<DeliveryIntent, ApiError> {
        let (_, command) = self.build_place_command(
            user,
            client_order_id,
            order,
            economics,
            leverage,
            reduce_only,
        )?;
        let index = self.clients.index_for_user(user)?;
        let response = self
            .clients
            .client_at(index)
            .place_intent(command)
            .await
            .map_err(delivery_client_error)?;
        self.intent_from_response(response, index)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn place_conditional(
        &self,
        user: u64,
        client_order_id: Option<&str>,
        order: &Order,
        reference_price: Fixed,
        trigger_kind: perp_types::TriggerKind,
        trigger_price: Fixed,
        leverage: u32,
        reduce_only: bool,
    ) -> Result<DeliveryConditionalIntent, ApiError> {
        if reference_price <= Fixed::ZERO {
            return Err(ApiError::bad_request(
                "conditional reference price must be positive",
            ));
        }
        if trigger_price <= Fixed::ZERO {
            return Err(ApiError::bad_request(
                "conditional trigger price must be positive",
            ));
        }
        let order_id = self.new_order_id();
        let client_key = client_order_id.map_or(order_id, |client_order_id| {
            matchengine_delivery_ledger::client::client_key(user, self.target, client_order_id)
        });
        let index = self.clients.index_for_user(user)?;
        let response = self
            .clients
            .client_at(index)
            .place_conditional(DeliveryCommand::PlaceDeliveryConditional {
                order_id,
                client_key,
                user,
                contract: self.contract_id,
                side: delivery_side(order.side),
                price: reference_price,
                volume: order.volume,
                leverage,
                reduce_only,
                trigger_kind: delivery_trigger_kind(trigger_kind),
                trigger_price,
                trigger_source: DeliveryTriggerSource::Mark,
                engine_order: *order,
            })
            .await
            .map_err(delivery_client_error)?;
        match response.outcome {
            DeliveryOutcome::Conditional {
                order_id, state, ..
            } => {
                self.remember_order(order_id, index);
                Ok(DeliveryConditionalIntent { order_id, state })
            }
            DeliveryOutcome::Rejected { code } => Err(delivery_error(code)),
            other => Err(ApiError::decode(format!(
                "unexpected delivery PlaceDeliveryConditional response: {other:?}"
            ))),
        }
    }

    pub async fn conditional(
        &self,
        order_id: u128,
    ) -> Result<Option<perp_types::ConditionalOrderView>, ApiError> {
        Ok(self
            .locate_conditional(order_id)
            .await?
            .map(|(_, view)| to_perp_conditional(view)))
    }

    pub async fn conditionals(
        &self,
        user: u64,
        limit: usize,
    ) -> Result<Vec<perp_types::ConditionalOrderView>, ApiError> {
        let rows = self
            .clients
            .for_user(user)?
            .conditionals(user, limit.clamp(1, 256))
            .await
            .map_err(delivery_client_error)?;
        Ok(rows.into_iter().map(to_perp_conditional).collect())
    }

    pub async fn cancel_conditional(&self, order_id: u128) -> Result<(), ApiError> {
        let index = self.conditional_shard_or_primary(order_id).await?;
        self.expect_ok(
            self.clients
                .client_at(index)
                .cancel_conditional(order_id)
                .await,
            "CancelDeliveryConditional",
        )
        .await
    }

    pub async fn bind(&self, order_id: u128, engine_sequence: u64) -> Result<(), ApiError> {
        let index = self.order_shard_or_primary(order_id).await?;
        self.expect_ok(
            self.clients
                .client_at(index)
                .bind(order_id, self.engine_id, engine_sequence)
                .await,
            "BindDeliveryOrder",
        )
        .await
    }

    pub async fn reject(&self, order_id: u128) -> Result<(), ApiError> {
        let index = self.order_shard_or_primary(order_id).await?;
        self.expect_ok(
            self.clients.client_at(index).reject(order_id).await,
            "RejectDeliveryOrder",
        )
        .await
    }

    pub async fn cancel_intent(&self, order_id: u128) -> Result<(), ApiError> {
        let index = self.order_shard_or_primary(order_id).await?;
        self.expect_ok(
            self.clients.client_at(index).cancel_intent(order_id).await,
            "CancelDeliveryIntent",
        )
        .await
    }

    pub async fn amend_intent(
        &self,
        order_id: u128,
        new_price: Fixed,
        new_open_volume: Fixed,
        new_hold_amount: Fixed,
    ) -> Result<(), ApiError> {
        let index = self.order_shard_or_primary(order_id).await?;
        self.expect_ok(
            self.clients
                .client_at(index)
                .amend_intent(order_id, new_price, new_open_volume, new_hold_amount)
                .await,
            "AmendDeliveryIntent",
        )
        .await
    }

    /// Recompute the amended base-coin hold from the live remaining hold and
    /// the replicated contract terms.
    pub async fn amended_hold(
        &self,
        order_id: u128,
        new_price: Fixed,
        new_open_volume: Fixed,
    ) -> Result<Fixed, ApiError> {
        let spec = self
            .contract()
            .await?
            .ok_or_else(|| ApiError::bad_request("delivery contract is not configured"))?;
        let Some((_, raw)) = self.locate_order_raw(order_id).await? else {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                "delivery_order_not_found",
                format!("no delivery order for intent {order_id}"),
            ));
        };
        let client = self.clients.for_user(raw.order.user)?;
        let remaining_hold = match client.hold_remaining(raw.order.hold_id).await {
            Ok(remaining) => remaining,
            Err(DeliveryClientError::Status(status))
                if status.code() == tonic::Code::InvalidArgument =>
            {
                None
            }
            Err(error) => return Err(delivery_client_error(error)),
        };
        amended_hold_amount(
            &spec,
            &raw.order,
            new_price,
            new_open_volume,
            remaining_hold,
        )
        .ok_or_else(|| ApiError::bad_request("invalid amended delivery margin terms"))
    }

    pub async fn cancel_order(&self, order_id: u128) -> Result<(), ApiError> {
        let index = self.order_shard_or_primary(order_id).await?;
        self.expect_ok(
            self.clients.client_at(index).cancel_order(order_id).await,
            "CancelDeliveryOrder",
        )
        .await
    }

    pub async fn confirm_amend(&self, order_id: u128) -> Result<(), ApiError> {
        let index = self.order_shard_or_primary(order_id).await?;
        self.expect_ok(
            self.clients.client_at(index).confirm_amend(order_id).await,
            "ConfirmAmend",
        )
        .await
    }

    pub async fn reject_amend(&self, order_id: u128) -> Result<(), ApiError> {
        let index = self.order_shard_or_primary(order_id).await?;
        self.expect_ok(
            self.clients.client_at(index).reject_amend(order_id).await,
            "RejectAmend",
        )
        .await
    }

    pub async fn order(&self, order_id: u128) -> Result<Option<perp_types::OrderView>, ApiError> {
        Ok(self
            .locate_order(order_id)
            .await?
            .map(|(_, view)| to_perp_order_view(view)))
    }

    pub async fn order_by_sequence(
        &self,
        sequence: u64,
    ) -> Result<Option<perp_types::OrderView>, ApiError> {
        for (index, route) in self.clients.routes().iter().enumerate() {
            if let Some(view) = route
                .client
                .order_by_sequence(self.target, sequence)
                .await
                .map_err(delivery_client_error)?
            {
                self.remember_order(view.order.id, index);
                return Ok(Some(to_perp_order_view(view)));
            }
        }
        Ok(None)
    }

    /// Resolves an engine sequence on the caller's ledger shard first, then
    /// falls back to the full route scan.
    pub async fn order_by_sequence_for_user(
        &self,
        sequence: u64,
        user: u64,
    ) -> Result<Option<perp_types::OrderView>, ApiError> {
        if let Ok(index) = self.clients.index_for_user(user)
            && let Some(view) = self
                .clients
                .client_at(index)
                .order_by_sequence(self.target, sequence)
                .await
                .map_err(delivery_client_error)?
        {
            self.remember_order(view.order.id, index);
            return Ok(Some(to_perp_order_view(view)));
        }
        self.order_by_sequence(sequence).await
    }

    pub async fn find_by_client_key(
        &self,
        user: u64,
        client_order_id: &str,
    ) -> Result<Option<perp_types::OrderView>, ApiError> {
        let key =
            matchengine_delivery_ledger::client::client_key(user, self.target, client_order_id);
        Ok(self
            .clients
            .for_user(user)?
            .order_by_client_key(user, key)
            .await
            .map_err(delivery_client_error)?
            .map(to_perp_order_view))
    }

    pub async fn wait_for_submit(
        &self,
        order_id: u128,
        timeout: Duration,
    ) -> Result<Option<perp_types::OrderView>, ApiError> {
        let index = self.wait_order_shard(order_id).await?;
        let wait = DeliveryWaitOrder {
            order_id,
            kind: DeliveryOutboxKind::Submit,
            wait_ms: crate::poll::wait_millis(timeout),
        };
        match self
            .clients
            .client_at(index)
            .wait_orders(std::slice::from_ref(&wait))
            .await
        {
            Ok(views) => Ok(views.into_iter().next().flatten().map(to_perp_order_view)),
            Err(DeliveryClientError::Status(status))
                if status.code() == tonic::Code::Unimplemented =>
            {
                self.wait_for_submit_polling(order_id, timeout).await
            }
            Err(error) => Err(delivery_client_error(error)),
        }
    }

    async fn wait_for_submit_polling(
        &self,
        order_id: u128,
        timeout: Duration,
    ) -> Result<Option<perp_types::OrderView>, ApiError> {
        let deadline = Instant::now() + timeout;
        let mut attempt = 0usize;
        let mut last = None;
        loop {
            if let Some(view) = self.order(order_id).await? {
                let settled =
                    view.order.state.is_terminal() || view.order.engine_sequence.is_some();
                last = Some(view);
                if settled || Instant::now() >= deadline {
                    return Ok(last);
                }
            }
            if Instant::now() >= deadline {
                return Ok(last);
            }
            tokio::time::sleep(crate::poll::wait_delay(attempt)).await;
            attempt += 1;
        }
    }

    pub async fn wait_for_cancel(
        &self,
        order_id: u128,
        timeout: Duration,
    ) -> Result<perp_types::OrderView, ApiError> {
        let index = self.wait_order_shard(order_id).await?;
        let wait = DeliveryWaitOrder {
            order_id,
            kind: DeliveryOutboxKind::Cancel,
            wait_ms: crate::poll::wait_millis(timeout),
        };
        match self
            .clients
            .client_at(index)
            .wait_orders(std::slice::from_ref(&wait))
            .await
        {
            Ok(views) => match views.into_iter().next().flatten() {
                Some(view) => Ok(to_perp_order_view(view)),
                None => Err(ApiError::new(
                    StatusCode::NOT_FOUND,
                    "order_not_found",
                    format!("no delivery order for intent {order_id}"),
                )),
            },
            Err(DeliveryClientError::Status(status))
                if status.code() == tonic::Code::Unimplemented =>
            {
                self.wait_for_cancel_polling(order_id, timeout).await
            }
            Err(error) => Err(delivery_client_error(error)),
        }
    }

    async fn wait_for_cancel_polling(
        &self,
        order_id: u128,
        timeout: Duration,
    ) -> Result<perp_types::OrderView, ApiError> {
        let deadline = Instant::now() + timeout;
        let mut attempt = 0usize;
        loop {
            let view = self.order(order_id).await?.ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "order_not_found",
                    format!("no delivery order for intent {order_id}"),
                )
            })?;
            let settled = view.order.state.is_terminal()
                || (!view.order.cancel_pending
                    && view.cancel != Some(perp_types::OutboxState::Pending));
            if settled || Instant::now() >= deadline {
                return Ok(view);
            }
            tokio::time::sleep(crate::poll::wait_delay(attempt)).await;
            attempt += 1;
        }
    }

    pub async fn wait_for_amend(
        &self,
        order_id: u128,
        timeout: Duration,
    ) -> Result<perp_types::OrderView, ApiError> {
        let index = self.wait_order_shard(order_id).await?;
        let wait = DeliveryWaitOrder {
            order_id,
            kind: DeliveryOutboxKind::Amend,
            wait_ms: crate::poll::wait_millis(timeout),
        };
        match self
            .clients
            .client_at(index)
            .wait_orders(std::slice::from_ref(&wait))
            .await
        {
            Ok(views) => match views.into_iter().next().flatten() {
                Some(view) => Ok(to_perp_order_view(view)),
                None => Err(ApiError::new(
                    StatusCode::NOT_FOUND,
                    "order_not_found",
                    format!("no delivery order for intent {order_id}"),
                )),
            },
            Err(DeliveryClientError::Status(status))
                if status.code() == tonic::Code::Unimplemented =>
            {
                self.wait_for_amend_polling(order_id, timeout).await
            }
            Err(error) => Err(delivery_client_error(error)),
        }
    }

    async fn wait_for_amend_polling(
        &self,
        order_id: u128,
        timeout: Duration,
    ) -> Result<perp_types::OrderView, ApiError> {
        let deadline = Instant::now() + timeout;
        let mut attempt = 0usize;
        loop {
            let view = self.order(order_id).await?.ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "order_not_found",
                    format!("no delivery order for intent {order_id}"),
                )
            })?;
            let settled = view.order.state.is_terminal()
                || view.order.pending_amend.is_none()
                || view.amend == Some(perp_types::OutboxState::Dead);
            if settled || Instant::now() >= deadline {
                return Ok(view);
            }
            tokio::time::sleep(crate::poll::wait_delay(attempt)).await;
            attempt += 1;
        }
    }

    /// Resolve an engine sequence even after the order became terminal.
    pub async fn order_for_sequence(
        &self,
        sequence: u64,
    ) -> Result<Option<perp_types::OrderView>, ApiError> {
        for (index, route) in self.clients.routes().iter().enumerate() {
            if let Some(view) = route
                .client
                .order_by_sequence(self.target, sequence)
                .await
                .map_err(delivery_client_error)?
            {
                self.remember_order(view.order.id, index);
                return Ok(Some(to_perp_order_view(view)));
            }
            if let Some(binding) = route
                .client
                .binding(self.target, sequence)
                .await
                .map_err(delivery_client_error)?
            {
                return Ok(route
                    .client
                    .order(binding.order_id)
                    .await
                    .map_err(delivery_client_error)?
                    .map(to_perp_order_view));
            }
        }
        Ok(None)
    }

    async fn user_state_native(
        &self,
        user: u64,
        asset: u32,
    ) -> Result<DeliveryUserStateView, ApiError> {
        let user_lock = {
            let mut locks = self.user_state_locks.lock().await;
            if locks.len() >= USER_STATE_CACHE_MAX_USERS {
                locks.clear();
            }
            locks
                .entry(user)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let _single_flight = user_lock.lock().await;
        let client = self.clients.for_user(user)?;
        let now = Instant::now();
        if let Some((fetched_at, view)) = self.user_state_cache.lock().await.get(&user)
            && now.duration_since(*fetched_at) < USER_STATE_CACHE_TTL
            && view.seq >= client.last_seq()
        {
            return Ok(view.clone());
        }
        let view = client
            .user_state(user, asset, self.contract_id, 256, 256)
            .await
            .map_err(delivery_client_error)?;
        let mut cache = self.user_state_cache.lock().await;
        cache.retain(|_, (fetched_at, _)| now.duration_since(*fetched_at) < USER_STATE_CACHE_TTL);
        if cache.len() >= USER_STATE_CACHE_MAX_USERS {
            cache.clear();
        }
        cache.insert(user, (now, view.clone()));
        Ok(view)
    }

    /// One coherent per-user read, projected onto the perp `UserStateView`
    /// shape (contract -> instrument, base asset -> collateral, no funding).
    #[allow(dead_code)]
    pub async fn user_state(
        &self,
        user: u64,
        asset: u32,
    ) -> Result<perp_types::UserStateView, ApiError> {
        Ok(to_perp_user_state(
            &self.user_state_native(user, asset).await?,
        ))
    }

    pub async fn user_state_now(
        &self,
        user: u64,
        asset: u32,
    ) -> Result<perp_types::UserStateView, ApiError> {
        let client = self.clients.for_user(user)?.clone();
        let contract_id = self.contract_id;
        let view = crate::poll::coalesce_user_state(
            &self.user_state_flights,
            (user, asset),
            client.last_seq(),
            move || async move {
                client
                    .user_state(user, asset, contract_id, 256, 256)
                    .await
                    .map_err(delivery_client_error)
            },
        )
        .await?;
        Ok(to_perp_user_state(&view))
    }

    pub async fn clear_user_state_cache(&self) {
        self.user_state_cache.lock().await.clear();
    }

    pub async fn account(
        &self,
        user: u64,
        asset: u32,
    ) -> Result<perp_types::AccountView, ApiError> {
        let view = self.user_state_native(user, asset).await?;
        Ok(to_perp_account(&view.account))
    }

    /// Replicated delivery risk view, projected onto the perp shape with
    /// `funding: None` (delivery has no funding).
    #[allow(dead_code)]
    pub async fn instrument_risk(
        &self,
    ) -> Result<Option<perp_types::InstrumentRiskView>, ApiError> {
        Ok(self.contract_risk().await?.map(to_perp_instrument_risk))
    }

    pub async fn orders_for_user(
        &self,
        user: u64,
        before_seq: u64,
        limit: usize,
    ) -> Result<Vec<perp_types::OrderView>, ApiError> {
        let views = self
            .clients
            .for_user(user)?
            .orders_for_user(user, before_seq, limit)
            .await
            .map_err(delivery_client_error)?;
        Ok(views.into_iter().map(to_perp_order_view).collect())
    }

    /// Single position read for one user, projected onto the perp shape.
    #[allow(dead_code)]
    pub async fn position(
        &self,
        user: u64,
        contract: u32,
    ) -> Result<Option<perp_types::PositionView>, ApiError> {
        let view = self
            .clients
            .for_user(user)?
            .position(user, contract)
            .await
            .map_err(delivery_client_error)?;
        Ok(view.map(to_perp_position_view))
    }

    pub async fn positions(&self, user: u64) -> Result<Vec<perp_types::PositionView>, ApiError> {
        let rows = self
            .clients
            .for_user(user)?
            .positions(user)
            .await
            .map_err(delivery_client_error)?;
        Ok(rows.into_iter().map(to_perp_position_view).collect())
    }

    /// Base asset id for the replicated delivery contract.
    #[allow(dead_code)]
    pub async fn base_asset(&self) -> Result<u32, ApiError> {
        let spec = self
            .contract()
            .await?
            .ok_or_else(|| ApiError::bad_request("delivery contract is not configured"))?;
        Ok(spec.base_asset)
    }

    /// Create a durable spot<->delivery base-coin collateral transfer.
    pub async fn begin_transfer(
        &self,
        transfer_id: u128,
        user: u64,
        amount: Fixed,
        direction: perp_types::BridgeDirection,
    ) -> Result<perp_types::BridgeTransfer, ApiError> {
        if amount <= Fixed::ZERO {
            return Err(ApiError::bad_request(
                "bridge transfer amount must be positive",
            ));
        }
        let spec = self
            .contract()
            .await?
            .ok_or_else(|| ApiError::bad_request("delivery contract is not configured"))?;
        let client = self.clients.for_user(user)?;
        let response = client
            .begin_bridge_transfer(
                transfer_id,
                user,
                spec.base_asset,
                amount,
                to_delivery_bridge_direction(direction),
                now_ms(),
            )
            .await
            .map_err(delivery_client_error)?;
        match response.outcome {
            DeliveryOutcome::BridgeTransfer { .. } => client
                .bridge_transfer(transfer_id)
                .await
                .map_err(delivery_client_error)?
                .map(to_perp_bridge_transfer)
                .ok_or_else(|| {
                    ApiError::decode("delivery bridge transfer disappeared after creation")
                }),
            DeliveryOutcome::Rejected { code } => Err(delivery_error(code)),
            other => Err(ApiError::decode(format!(
                "unexpected delivery BeginBridgeTransfer response: {other:?}"
            ))),
        }
    }

    /// One bridge transfer by id.
    #[allow(dead_code)]
    pub async fn transfer(
        &self,
        transfer_id: u128,
    ) -> Result<Option<perp_types::BridgeTransfer>, ApiError> {
        for route in self.clients.routes() {
            if let Some(transfer) = route
                .client
                .bridge_transfer(transfer_id)
                .await
                .map_err(delivery_client_error)?
            {
                return Ok(Some(to_perp_bridge_transfer(transfer)));
            }
        }
        Ok(None)
    }

    /// Recent transfers for one user, newest first.
    #[allow(dead_code)]
    pub async fn transfers(
        &self,
        user: u64,
        limit: usize,
    ) -> Result<Vec<perp_types::BridgeTransferView>, ApiError> {
        let views = self.transfer_views_native(user, limit).await?;
        Ok(views.into_iter().map(to_perp_bridge_view).collect())
    }

    /// Native delivery bridge views for the unified wallet history.
    pub async fn transfer_views_native(
        &self,
        user: u64,
        limit: usize,
    ) -> Result<Vec<DeliveryBridgeTransferView>, ApiError> {
        let value = self
            .clients
            .for_user(user)?
            .read_json(&format!("bridges:user:{user}:{}", limit.clamp(1, 4096)))
            .await
            .map_err(delivery_client_error)?;
        serde_json::from_value(value)
            .map_err(|error| ApiError::decode(format!("delivery bridge transfers: {error}")))
    }

    /// Replicated bridge transfers for one user (newest first).
    #[allow(dead_code)]
    pub async fn bridge_transfers_for_user(
        &self,
        user: u64,
        limit: usize,
    ) -> Result<Vec<perp_types::BridgeTransfer>, ApiError> {
        let value = self
            .clients
            .for_user(user)?
            .read_json(&format!("bridges:user:{user}:{}", limit.clamp(1, 4096)))
            .await
            .map_err(delivery_client_error)?;
        let views: Vec<DeliveryBridgeTransferView> = serde_json::from_value(value)
            .map_err(|error| ApiError::decode(format!("delivery bridge transfers: {error}")))?;
        views
            .into_iter()
            .map(|view| {
                view.into_transfer()
                    .map(to_perp_bridge_transfer)
                    .map_err(|error| ApiError::decode(format!("delivery bridge transfer: {error}")))
            })
            .collect()
    }

    async fn submit_order_command_batch(
        &self,
        items: Vec<(usize, usize, DeliveryCommand)>,
        expected: usize,
    ) -> Result<Vec<Result<(), ApiError>>, ApiError> {
        let mut groups: std::collections::BTreeMap<usize, Vec<(usize, DeliveryCommand)>> =
            std::collections::BTreeMap::new();
        for (position, index, command) in items {
            groups.entry(index).or_default().push((position, command));
        }
        let mut results: Vec<Option<Result<(), ApiError>>> = (0..expected).map(|_| None).collect();
        for (index, group) in groups {
            let commands: Vec<DeliveryCommand> =
                group.iter().map(|(_, command)| command.clone()).collect();
            let responses = self
                .clients
                .client_at(index)
                .submit_batch(&commands)
                .await
                .map_err(delivery_client_error)?;
            if responses.len() != group.len() {
                return Err(ApiError::decode(format!(
                    "delivery ledger batch returned {} responses for {} commands",
                    responses.len(),
                    group.len()
                )));
            }
            for ((position, _), response) in group.into_iter().zip(responses) {
                let item = match response.outcome {
                    DeliveryOutcome::Rejected { code } => Err(delivery_error(code)),
                    _ => Ok(()),
                };
                results[position] = Some(item);
            }
        }
        Ok(results
            .into_iter()
            .map(|result| result.unwrap_or_else(|| Err(ApiError::decode("missing response"))))
            .collect())
    }

    pub async fn reject_intents(
        &self,
        order_ids: &[u128],
    ) -> Result<Vec<Result<(), ApiError>>, ApiError> {
        let mut items = Vec::with_capacity(order_ids.len());
        for (position, order_id) in order_ids.iter().enumerate() {
            let index = self.order_shard_or_primary(*order_id).await?;
            items.push((
                position,
                index,
                DeliveryCommand::RejectDeliveryOrder {
                    order_id: *order_id,
                },
            ));
        }
        self.submit_order_command_batch(items, order_ids.len())
            .await
    }

    pub async fn bind_orders(
        &self,
        binds: &[(u128, u64)],
    ) -> Result<Vec<Result<(), ApiError>>, ApiError> {
        let mut items = Vec::with_capacity(binds.len());
        for (position, &(order_id, engine_sequence)) in binds.iter().enumerate() {
            let index = self.order_shard_or_primary(order_id).await?;
            items.push((
                position,
                index,
                DeliveryCommand::BindDeliveryOrder {
                    order_id,
                    engine_id: self.engine_id,
                    engine_sequence,
                    cell: 0,
                },
            ));
        }
        self.submit_order_command_batch(items, binds.len()).await
    }

    pub async fn cancel_intents(
        &self,
        order_ids: &[u128],
    ) -> Result<Vec<Result<(), ApiError>>, ApiError> {
        let mut items = Vec::with_capacity(order_ids.len());
        for (position, order_id) in order_ids.iter().enumerate() {
            let index = self.order_shard_or_primary(*order_id).await?;
            items.push((
                position,
                index,
                DeliveryCommand::CancelDeliveryIntent {
                    order_id: *order_id,
                },
            ));
        }
        self.submit_order_command_batch(items, order_ids.len())
            .await
    }

    pub async fn cancel_orders(
        &self,
        order_ids: &[u128],
    ) -> Result<Vec<Result<(), ApiError>>, ApiError> {
        let mut items = Vec::with_capacity(order_ids.len());
        for (position, order_id) in order_ids.iter().enumerate() {
            let index = self.order_shard_or_primary(*order_id).await?;
            items.push((
                position,
                index,
                DeliveryCommand::CancelDeliveryOrder {
                    order_id: *order_id,
                },
            ));
        }
        self.submit_order_command_batch(items, order_ids.len())
            .await
    }

    /// Bounded wait for several delivery intents using one ledger
    /// `WaitOrders` RPC per shard (falling back to coalesced `GetOrders`
    /// polling against an older ledger).
    pub async fn wait_for_submits(
        &self,
        waits: &[(u128, Duration)],
    ) -> Vec<Result<Option<perp_types::OrderView>, ApiError>> {
        let mut results: Vec<Option<Result<Option<perp_types::OrderView>, ApiError>>> =
            (0..waits.len()).map(|_| None).collect();
        let mut groups: DeliverySubmitWaitGroups = std::collections::BTreeMap::new();
        let started = Instant::now();
        for (position, (order_id, timeout)) in waits.iter().enumerate() {
            let shard = match self.cached_order_shard(*order_id) {
                Some(index) => index,
                None => match self.order_shard_or_primary(*order_id).await {
                    Ok(index) => index,
                    Err(error) => {
                        results[position] = Some(Err(error));
                        continue;
                    }
                },
            };
            groups
                .entry(shard)
                .or_default()
                .push((position, *order_id, started + *timeout, None));
        }
        for (index, mut items) in groups {
            let now = Instant::now();
            let specs: Vec<DeliveryWaitOrder> = items
                .iter()
                .map(|(_, order_id, deadline, _)| DeliveryWaitOrder {
                    order_id: *order_id,
                    kind: DeliveryOutboxKind::Submit,
                    wait_ms: crate::poll::wait_millis(deadline.saturating_duration_since(now)),
                })
                .collect();
            match self.clients.client_at(index).wait_orders(&specs).await {
                Ok(views) if views.len() == items.len() => {
                    for ((position, _, _, _), view) in items.into_iter().zip(views) {
                        results[position] = Some(Ok(view.map(to_perp_order_view)));
                    }
                }
                Ok(views) => {
                    let error = ApiError::decode(format!(
                        "delivery ledger WaitOrders returned {} views for {} ids",
                        views.len(),
                        items.len()
                    ));
                    for (position, _, _, last) in items.drain(..) {
                        results[position] = Some(match last {
                            Some(view) => Ok(Some(view)),
                            None => Err(error.clone()),
                        });
                    }
                }
                Err(DeliveryClientError::Status(status))
                    if status.code() == tonic::Code::Unimplemented =>
                {
                    self.wait_for_submits_polling(index, items, &mut results)
                        .await;
                }
                Err(error) => {
                    let error = delivery_client_error(error);
                    for (position, _, _, last) in items.drain(..) {
                        results[position] = Some(match last {
                            Some(view) => Ok(Some(view)),
                            None => Err(error.clone()),
                        });
                    }
                }
            }
        }
        results
            .into_iter()
            .map(|result| {
                result.unwrap_or_else(|| Err(ApiError::decode("missing submit wait result")))
            })
            .collect()
    }

    async fn wait_for_submits_polling(
        &self,
        index: usize,
        mut items: Vec<DeliverySubmitWaitItem>,
        results: &mut [Option<Result<Option<perp_types::OrderView>, ApiError>>],
    ) {
        let mut attempt = 0usize;
        loop {
            let ids: Vec<u128> = items.iter().map(|(_, id, _, _)| *id).collect();
            let views = match self.clients.client_at(index).orders(&ids).await {
                Ok(views) if views.len() == ids.len() => views,
                Ok(views) => {
                    let error = ApiError::decode(format!(
                        "delivery ledger GetOrders returned {} views for {} ids",
                        views.len(),
                        ids.len()
                    ));
                    for (position, _, _, last) in items.drain(..) {
                        results[position] = Some(match last {
                            Some(view) => Ok(Some(view)),
                            None => Err(error.clone()),
                        });
                    }
                    break;
                }
                Err(error) => {
                    let error = delivery_client_error(error);
                    for (position, _, _, last) in items.drain(..) {
                        results[position] = Some(match last {
                            Some(view) => Ok(Some(view)),
                            None => Err(error.clone()),
                        });
                    }
                    break;
                }
            };
            let now = Instant::now();
            let mut remaining = Vec::with_capacity(items.len());
            for ((position, order_id, deadline, mut last), view) in items.into_iter().zip(views) {
                let converted = view.map(to_perp_order_view);
                if converted.is_some() {
                    last = converted;
                }
                let settled = last.as_ref().is_some_and(|view| {
                    view.order.state.is_terminal() || view.order.engine_sequence.is_some()
                });
                if settled || now >= deadline {
                    results[position] = Some(Ok(last));
                } else {
                    remaining.push((position, order_id, deadline, last));
                }
            }
            if remaining.is_empty() {
                break;
            }
            items = remaining;
            tokio::time::sleep(crate::poll::wait_delay(attempt)).await;
            attempt += 1;
        }
    }

    async fn expect_ok(
        &self,
        response: Result<DeliveryResponse, DeliveryClientError>,
        _command: &str,
    ) -> Result<(), ApiError> {
        match response.map_err(delivery_client_error)?.outcome {
            DeliveryOutcome::Rejected { code } => Err(delivery_error(code)),
            _ => Ok(()),
        }
    }

    fn new_order_id(&self) -> u128 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_millis());
        let sequence = u128::from(self.next_id.fetch_add(1, Ordering::Relaxed));
        (now << 32) | sequence
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

fn delivery_client_error(error: DeliveryClientError) -> ApiError {
    if let DeliveryClientError::Status(status) = &error
        && status.code() == tonic::Code::ResourceExhausted
    {
        let retry_ms = status
            .metadata()
            .get("retry-after-ms")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("10");
        return ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "delivery_read_budget",
            format!("{} (retry after {retry_ms} ms)", status.message()),
        );
    }
    ApiError::new(
        StatusCode::BAD_GATEWAY,
        "delivery_ledger_error",
        error.to_string(),
    )
}

fn delivery_error(code: DeliveryErrorCode) -> ApiError {
    match code {
        DeliveryErrorCode::InsufficientCollateral => ApiError::new(
            StatusCode::BAD_REQUEST,
            "insufficient_collateral",
            "insufficient delivery base-coin collateral for the requested margin",
        ),
        DeliveryErrorCode::UnknownOrder | DeliveryErrorCode::UnknownSequence => ApiError::new(
            StatusCode::NOT_FOUND,
            "delivery_order_not_found",
            "delivery order or engine sequence is not known to the ledger",
        ),
        DeliveryErrorCode::DuplicateClientKey | DeliveryErrorCode::TransferConflict => {
            ApiError::conflict(
                "delivery_conflict",
                "delivery ledger reported a conflicting idempotency key",
            )
        }
        DeliveryErrorCode::StaleMark => ApiError::conflict(
            "stale_mark",
            "the delivery mark checkpoint is stale; retry after a fresh checkpoint",
        ),
        DeliveryErrorCode::UnknownContract => ApiError::new(
            StatusCode::BAD_REQUEST,
            "delivery_unknown_contract",
            "the delivery contract is not configured on the ledger",
        ),
        DeliveryErrorCode::ContractNotTrading
        | DeliveryErrorCode::TargetClosed
        | DeliveryErrorCode::ContractExists => ApiError::new(
            StatusCode::BAD_REQUEST,
            "delivery_contract_not_trading",
            "the delivery contract is not accepting this order",
        ),
        DeliveryErrorCode::BridgeNotBacked => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "bridge_not_backed",
            "delivery bridge backing is not reconciled; new risk is paused",
        ),
        DeliveryErrorCode::AmendPending => ApiError::conflict(
            "delivery_amend_pending",
            "a delivery amend is already pending for this order",
        ),
        DeliveryErrorCode::SettlementConflict => ApiError::conflict(
            "delivery_settlement_conflict",
            "a conflicting delivery settlement record already exists",
        ),
        DeliveryErrorCode::InvalidOrder | DeliveryErrorCode::PositionLimit => ApiError::new(
            StatusCode::BAD_REQUEST,
            "delivery_invalid_order",
            code.as_str(),
        ),
        other => ApiError::bad_request(other.as_str()),
    }
}

fn delivery_side(side: OrderSide) -> DeliveryOrderSide {
    match side {
        OrderSide::Buy => DeliveryOrderSide::Buy,
        OrderSide::Sell => DeliveryOrderSide::Sell,
    }
}

fn delivery_trigger_kind(kind: perp_types::TriggerKind) -> DeliveryTriggerKind {
    match kind {
        perp_types::TriggerKind::TakeProfit => DeliveryTriggerKind::TakeProfit,
        perp_types::TriggerKind::StopLoss => DeliveryTriggerKind::StopLoss,
        perp_types::TriggerKind::Liquidate => DeliveryTriggerKind::Liquidate,
        perp_types::TriggerKind::Adl => DeliveryTriggerKind::Adl,
    }
}

fn to_perp_side(side: DeliveryOrderSide) -> perp_types::OrderSide {
    match side {
        DeliveryOrderSide::Buy => perp_types::OrderSide::Buy,
        DeliveryOrderSide::Sell => perp_types::OrderSide::Sell,
    }
}

fn to_perp_order_state(state: DeliveryOrderState) -> perp_types::OrderState {
    match state {
        DeliveryOrderState::PendingSubmit => perp_types::OrderState::PendingSubmit,
        DeliveryOrderState::Open => perp_types::OrderState::Open,
        DeliveryOrderState::PartiallyFilled => perp_types::OrderState::PartiallyFilled,
        DeliveryOrderState::Filled => perp_types::OrderState::Filled,
        DeliveryOrderState::Cancelled => perp_types::OrderState::Cancelled,
        DeliveryOrderState::Rejected => perp_types::OrderState::Rejected,
        DeliveryOrderState::Expired => perp_types::OrderState::Expired,
        DeliveryOrderState::Unknown => perp_types::OrderState::Unknown,
    }
}

fn to_perp_outbox_state(state: DeliveryOutboxState) -> perp_types::OutboxState {
    match state {
        DeliveryOutboxState::Pending => perp_types::OutboxState::Pending,
        DeliveryOutboxState::Done => perp_types::OutboxState::Done,
        DeliveryOutboxState::Dead => perp_types::OutboxState::Dead,
    }
}

fn to_perp_position_state(state: DeliveryPositionState) -> perp_types::PositionState {
    match state {
        DeliveryPositionState::Open => perp_types::PositionState::Open,
        DeliveryPositionState::Liquidating => perp_types::PositionState::Liquidating,
        DeliveryPositionState::Closed => perp_types::PositionState::Closed,
    }
}

fn to_perp_account(view: &DeliveryAccountView) -> perp_types::AccountView {
    perp_types::AccountView {
        available: view.available,
        held: view.held,
        seq: view.seq,
    }
}

fn to_perp_mark_point(point: DeliveryMarkPoint) -> perp_types::MarkPoint {
    perp_types::MarkPoint {
        index: point.index,
        mark: point.mark,
        timestamp_ms: point.timestamp_ms,
    }
}

fn to_perp_insurance(fund: DeliveryInsuranceFund) -> perp_types::InsuranceFund {
    perp_types::InsuranceFund {
        pool: fund.pool,
        balance: fund.balance,
    }
}

fn to_perp_position(position: DeliveryPosition) -> perp_types::Position {
    perp_types::Position {
        user: position.user,
        instrument: position.contract,
        size: position.size,
        entry_price: position.entry_price,
        margin: position.margin,
        realized_pnl: position.realized_pnl,
        funding_index: Fixed::ZERO,
        liquidation_price: position.liquidation_price,
        state: to_perp_position_state(position.state),
        opened_seq: position.opened_seq,
        updated_seq: position.updated_seq,
    }
}

fn to_perp_position_view(view: DeliveryPositionView) -> perp_types::PositionView {
    perp_types::PositionView {
        position: to_perp_position(view.position),
        mark: view.mark.map(to_perp_mark_point),
    }
}

fn to_perp_position_risk(risk: DeliveryPositionRisk) -> perp_types::PositionRisk {
    perp_types::PositionRisk {
        user: risk.user,
        instrument: risk.contract,
        size: risk.size,
        entry_price: risk.entry_price,
        margin: risk.margin,
        mark: risk.mark,
        equity: risk.equity,
        unrealized_pnl: risk.unrealized_pnl,
        maintenance_margin: risk.maintenance_margin,
        health: risk.health,
        liquidation_price: risk.liquidation_price,
        adl_rank: risk.adl_rank,
    }
}

fn to_perp_instrument_risk(view: DeliveryContractRiskView) -> perp_types::InstrumentRiskView {
    perp_types::InstrumentRiskView {
        instrument: view.contract,
        mark: view.mark.map(to_perp_mark_point),
        funding: None,
        insurance: view.insurance.map(to_perp_insurance),
        open_interest: view.open_interest,
        positions: view.positions,
        seq: view.seq,
    }
}

fn to_perp_pending_amend(amend: DeliveryPendingAmend) -> perp_types::PendingAmend {
    perp_types::PendingAmend {
        new_price: amend.new_price,
        new_volume: amend.new_volume,
        target_hold: amend.target_hold,
        previous_price: amend.previous_price,
        previous_volume: amend.previous_volume,
        previous_hold: amend.previous_hold,
        delta_hold: amend.delta_hold,
        release_pending: amend.release_pending,
    }
}

fn to_perp_order_view(view: DeliveryOrderView) -> perp_types::OrderView {
    let order = view.order;
    perp_types::OrderView {
        order: perp_types::OrderIntent {
            id: order.id,
            client_key: order.client_key,
            user: order.user,
            instrument: order.contract,
            side: to_perp_side(order.side),
            price: order.price,
            volume: order.volume,
            filled_volume: order.filled_volume,
            reduce_only: order.reduce_only,
            leverage: order.leverage,
            hold_id: order.hold_id,
            hold_asset: order.hold_asset,
            hold_amount: order.hold_amount,
            state: to_perp_order_state(order.state),
            cancel_pending: order.cancel_pending,
            pending_amend: order.pending_amend.map(to_perp_pending_amend),
            engine_id: order.engine_id,
            engine_sequence: order.engine_sequence,
            cell: order.cell,
            decision_id: order.decision_id,
            engine_order: order.engine_order,
            created_seq: order.created_seq,
            updated_seq: order.updated_seq,
        },
        submit: to_perp_outbox_state(view.submit),
        cancel: view.cancel.map(to_perp_outbox_state),
        amend: view.amend.map(to_perp_outbox_state),
        client_order_id: view.client_order_id,
    }
}

fn to_perp_conditional(view: DeliveryConditionalOrderView) -> perp_types::ConditionalOrderView {
    perp_types::ConditionalOrderView {
        id: view.id,
        client_key: view.client_key,
        user: view.user,
        instrument: view.contract,
        side: view.side,
        price: view.price,
        volume: view.volume,
        leverage: view.leverage,
        reduce_only: view.reduce_only,
        trigger_kind: view.trigger_kind,
        trigger_price: view.trigger_price,
        trigger_source: view.trigger_source,
        order_type: view.order_type,
        state: view.state,
        decision_id: view.decision_id,
        created_seq: view.created_seq,
        updated_seq: view.updated_seq,
    }
}

fn to_perp_bridge_direction(direction: DeliveryBridgeDirection) -> perp_types::BridgeDirection {
    match direction {
        DeliveryBridgeDirection::Deposit => perp_types::BridgeDirection::Deposit,
        DeliveryBridgeDirection::Withdraw => perp_types::BridgeDirection::Withdraw,
    }
}

fn to_delivery_bridge_direction(direction: perp_types::BridgeDirection) -> DeliveryBridgeDirection {
    match direction {
        perp_types::BridgeDirection::Deposit => DeliveryBridgeDirection::Deposit,
        perp_types::BridgeDirection::Withdraw => DeliveryBridgeDirection::Withdraw,
    }
}

fn to_perp_bridge_state(state: DeliveryBridgeState) -> perp_types::BridgeState {
    match state {
        DeliveryBridgeState::Pending => perp_types::BridgeState::Pending,
        DeliveryBridgeState::SpotSourceApplied => perp_types::BridgeState::SpotSourceApplied,
        DeliveryBridgeState::SpotDestinationApplied => {
            perp_types::BridgeState::SpotDestinationApplied
        }
        DeliveryBridgeState::DeliveryApplied => perp_types::BridgeState::PerpApplied,
        DeliveryBridgeState::Complete => perp_types::BridgeState::Complete,
        DeliveryBridgeState::Failed => perp_types::BridgeState::Failed,
    }
}

fn to_perp_bridge_transfer(transfer: DeliveryBridgeTransfer) -> perp_types::BridgeTransfer {
    perp_types::BridgeTransfer {
        transfer_id: transfer.transfer_id,
        user: transfer.user,
        asset: transfer.asset,
        amount: transfer.amount,
        direction: to_perp_bridge_direction(transfer.direction),
        state: to_perp_bridge_state(transfer.state),
        reason: transfer.reason,
        created_ms: transfer.created_ms,
        updated_ms: transfer.updated_ms,
        updated_seq: transfer.updated_seq,
    }
}

fn to_perp_bridge_view(view: DeliveryBridgeTransferView) -> perp_types::BridgeTransferView {
    perp_types::BridgeTransferView {
        transfer_id: view.transfer_id,
        user: view.user,
        asset: view.asset,
        amount: view.amount,
        direction: to_perp_bridge_direction(view.direction),
        state: to_perp_bridge_state(view.state),
        reason: view.reason,
        created_ms: view.created_ms,
        updated_ms: view.updated_ms,
        updated_seq: view.updated_seq,
    }
}

pub(crate) fn to_perp_user_state(view: &DeliveryUserStateView) -> perp_types::UserStateView {
    perp_types::UserStateView {
        user: view.user,
        asset: view.asset,
        instrument: view.contract,
        account: to_perp_account(&view.account),
        positions: view
            .positions
            .iter()
            .cloned()
            .map(to_perp_position_view)
            .collect(),
        conditionals: view
            .conditionals
            .iter()
            .cloned()
            .map(to_perp_conditional)
            .collect(),
        transfers: view
            .transfers
            .iter()
            .cloned()
            .map(to_perp_bridge_view)
            .collect(),
        mark: view.mark.map(to_perp_mark_point),
        instrument_risk: view.contract_risk.map(to_perp_instrument_risk),
        account_risk: view.account_risk.map(to_perp_position_risk),
        seq: view.seq,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use matchengine_raft::order_book::OrderType;

    fn spec() -> ContractSpec {
        ContractSpec {
            contract_id: 1,
            target: 1,
            symbol_id: 1,
            base_asset: 2,
            quote_asset: 4,
            contract_multiplier: Fixed::from_units(100),
            price_tick: Fixed::from_units(1),
            qty_step: Fixed::from_units(1),
            min_order: Fixed::from_units(1),
            max_position: Fixed::from_units(1_000),
            max_order: Fixed::from_units(1_000),
            max_leverage: 20,
            margin_tiers: vec![matchengine_delivery_ledger::types::DeliveryMarginTier {
                max_notional_base: Fixed::from_units(1_000_000),
                max_leverage: 20,
                maintenance_margin_rate: Fixed::from_units(1) / Fixed::from_units(100),
                maintenance_amount_base: Fixed::ZERO,
            }],
            maker_fee_rate: Fixed::from_units(1) / Fixed::from_units(1_000),
            taker_fee_rate: Fixed::from_units(2) / Fixed::from_units(1_000),
            settlement_fee_rate: Fixed::from_units(2) / Fixed::from_units(1_000),
            liquidation_fee_rate: Fixed::ZERO,
            price_band_bps: 500,
            insurance_pool: 1,
            max_mark_age_ms: 5_000,
            max_mark_deviation_bps: 500,
            expiry_ts: 2_000_000_000_000,
            last_trade_ts: 2_000_000_000_000,
            settlement_ts: 2_000_000_005_000,
            cutoff_before_expiry_ms: 600_000,
            settlement_window_ms: 1_800_000,
            min_settlement_samples: 1_800,
            settlement_sources: Vec::new(),
            delist_after_ms: 0,
            status: DeliveryContractStatus::Trading,
            contract_type: matchengine_delivery_ledger::types::DeliveryContractType::CurrentQuarter,
            display_alias: "BTCUSD_QUARTER".to_string(),
        }
    }

    fn mark_body(healthy: bool, mark: &str, timestamp_ms: u64, reason: &str) -> String {
        mark_body_full(
            healthy,
            mark,
            timestamp_ms,
            reason,
            false,
            &["binance", "okx"],
        )
    }

    fn mark_body_full(
        healthy: bool,
        mark: &str,
        timestamp_ms: u64,
        reason: &str,
        live: bool,
        sources: &[&str],
    ) -> String {
        serde_json::json!({
            "instrument": 1,
            "epoch": 1,
            "mark": mark,
            "index": mark,
            "timestampMs": timestamp_ms,
            "healthy": healthy,
            "reason": reason,
            "sources": sources,
            "live": live,
        })
        .to_string()
    }

    fn spawn_mark_service(status: &'static str, body: String) -> String {
        spawn_mark_service_shared(status, Arc::new(std::sync::Mutex::new(body)))
    }

    fn spawn_mark_service_shared(
        status: &'static str,
        body: Arc<std::sync::Mutex<String>>,
    ) -> String {
        spawn_mark_service_counted(status, body).0
    }

    fn spawn_mark_service_counted(
        status: &'static str,
        body: Arc<std::sync::Mutex<String>>,
    ) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::Read;
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_task = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut request = [0u8; 2048];
                let _ = stream.read(&mut request);
                hits_task.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let body = body
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (format!("http://{addr}"), hits)
    }

    fn enforcement(mark_addr: Option<&str>) -> DeliveryEnforcement {
        DeliveryEnforcement::new("127.0.0.1:1", mark_addr, 1, 1, 1).unwrap()
    }

    fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    }

    fn order(price: Fixed) -> Order {
        let mut order = Order::new(OrderSide::Buy, price, Fixed::from_units(1), 0);
        order.symbol_id = 1;
        order.live = OrderType::Limit;
        order
    }

    #[tokio::test]
    async fn healthy_in_band_order_passes_and_reads_the_mark() {
        let addr = spawn_mark_service("200 OK", mark_body(true, "100", now(), ""));
        let delivery = enforcement(Some(&addr));
        delivery
            .guard_order(&spec(), &order(Fixed::from_units(104)), false)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn healthy_mark_read_is_cached_until_ttl() {
        let body = Arc::new(std::sync::Mutex::new(mark_body(true, "100", now(), "")));
        let (addr, hits) = spawn_mark_service_counted("200 OK", Arc::clone(&body));
        let delivery = enforcement(Some(&addr));
        delivery
            .guard_order(&spec(), &order(Fixed::from_units(100)), false)
            .await
            .unwrap();
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        delivery
            .guard_order(&spec(), &order(Fixed::from_units(100)), false)
            .await
            .unwrap();
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        tokio::time::sleep(MARK_CACHE_TTL + Duration::from_millis(10)).await;
        delivery
            .guard_order(&spec(), &order(Fixed::from_units(100)), false)
            .await
            .unwrap();
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn out_of_band_limit_price_is_rejected_before_the_ledger() {
        let addr = spawn_mark_service("200 OK", mark_body(true, "100", now(), ""));
        let delivery = enforcement(Some(&addr));
        let error = delivery
            .guard_order(&spec(), &order(Fixed::from_units(106)), false)
            .await
            .unwrap_err();
        assert_eq!(error.status, StatusCode::BAD_REQUEST);
        assert_eq!(error.kind, "delivery_price_band");
        assert!(error.message.contains("600 bps"), "{error}");
    }

    #[tokio::test]
    async fn stale_mark_halts_new_risk_but_not_a_reduce() {
        let addr = spawn_mark_service("200 OK", mark_body(true, "100", now() - 60_000, ""));
        let delivery = enforcement(Some(&addr));
        let error = delivery
            .guard_order(&spec(), &order(Fixed::from_units(100)), false)
            .await
            .unwrap_err();
        assert_eq!(error.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.kind, "delivery_mark_stale");
        delivery
            .guard_order(&spec(), &order(Fixed::ZERO), true)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn unhealthy_mark_halts_new_risk_with_the_reason() {
        let addr = spawn_mark_service(
            "200 OK",
            mark_body(false, "100", now(), "mark/index deviation"),
        );
        let delivery = enforcement(Some(&addr));
        let error = delivery
            .guard_order(&spec(), &order(Fixed::from_units(100)), false)
            .await
            .unwrap_err();
        assert_eq!(error.kind, "delivery_mark_unhealthy");
        assert!(error.message.contains("mark/index deviation"), "{error}");
    }

    #[tokio::test]
    async fn live_mock_only_mark_is_rejected_while_offline_mock_is_allowed() {
        let live_addr = spawn_mark_service(
            "200 OK",
            mark_body_full(true, "100", now(), "", true, &["mock"]),
        );
        let delivery = enforcement(Some(&live_addr));
        let error = delivery
            .guard_order(&spec(), &order(Fixed::from_units(100)), false)
            .await
            .unwrap_err();
        assert_eq!(error.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.kind, "delivery_mark_unhealthy");
        assert!(error.message.contains("provenance"), "{error}");
        delivery
            .guard_order(&spec(), &order(Fixed::ZERO), true)
            .await
            .unwrap();

        let empty_addr =
            spawn_mark_service("200 OK", mark_body_full(true, "100", now(), "", true, &[]));
        let error = enforcement(Some(&empty_addr))
            .guard_order(&spec(), &order(Fixed::from_units(100)), false)
            .await
            .unwrap_err();
        assert_eq!(error.kind, "delivery_mark_unhealthy");

        let offline_addr = spawn_mark_service(
            "200 OK",
            mark_body_full(true, "100", now(), "", false, &["mock"]),
        );
        enforcement(Some(&offline_addr))
            .guard_order(&spec(), &order(Fixed::from_units(104)), false)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn mark_deviation_from_previous_accepted_mark_is_rejected() {
        let body = Arc::new(std::sync::Mutex::new(mark_body_full(
            true,
            "100",
            now(),
            "",
            true,
            &["binance"],
        )));
        let addr = spawn_mark_service_shared("200 OK", Arc::clone(&body));
        let delivery = enforcement(Some(&addr));
        delivery
            .guard_order(&spec(), &order(Fixed::from_units(100)), false)
            .await
            .unwrap();

        tokio::time::sleep(MARK_CACHE_TTL + Duration::from_millis(10)).await;
        *body.lock().unwrap() = mark_body_full(true, "200", now(), "", true, &["binance"]);
        let error = delivery
            .guard_order(&spec(), &order(Fixed::from_units(200)), false)
            .await
            .unwrap_err();
        assert_eq!(error.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.kind, "delivery_mark_unhealthy");
        assert!(error.message.contains("last accepted mark"), "{error}");
        assert!(error.message.contains("10000 bps"), "{error}");

        tokio::time::sleep(MARK_CACHE_TTL + Duration::from_millis(10)).await;
        *body.lock().unwrap() = mark_body_full(true, "104", now(), "", true, &["binance"]);
        delivery
            .guard_order(&spec(), &order(Fixed::from_units(104)), false)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn close_only_allows_reduce_only_and_rejects_new_risk() {
        let mut spec = spec();
        spec.status = DeliveryContractStatus::CloseOnly;
        let delivery = enforcement(None);
        let error = delivery
            .guard_order(&spec, &order(Fixed::from_units(100)), false)
            .await
            .unwrap_err();
        assert_eq!(error.kind, "delivery_contract_not_trading");
        delivery
            .guard_order(&spec, &order(Fixed::from_units(100)), true)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn expiry_halt_and_settling_reject_even_reduce_only() {
        let delivery = enforcement(None);
        for status in [
            DeliveryContractStatus::ExpiryHalt,
            DeliveryContractStatus::Settling,
            DeliveryContractStatus::Settled,
            DeliveryContractStatus::Delisted,
        ] {
            let mut spec = spec();
            spec.status = status;
            assert!(
                delivery
                    .guard_order(&spec, &order(Fixed::from_units(100)), false)
                    .await
                    .is_err()
            );
            assert!(
                delivery
                    .guard_order(&spec, &order(Fixed::from_units(100)), true)
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn mark_service_errors_fail_closed() {
        let addr = spawn_mark_service("503 Service Unavailable", "{}".to_string());
        let delivery = enforcement(Some(&addr));
        let error = delivery
            .guard_order(&spec(), &order(Fixed::from_units(100)), false)
            .await
            .unwrap_err();
        assert_eq!(error.kind, "delivery_mark_unavailable");
    }

    #[tokio::test]
    async fn snake_case_mark_payload_is_accepted() {
        let addr = spawn_mark_service(
            "200 OK",
            serde_json::json!({
                "mark": "100",
                "index": "99",
                "timestamp_ms": now(),
                "healthy": true,
                "reason": "",
                "epoch": 7
            })
            .to_string(),
        );
        let delivery = enforcement(Some(&addr));
        let view = delivery.mark_view().await.unwrap().unwrap();
        assert_eq!(view.contract, 1);
        assert_eq!(view.epoch, 7);
        assert_eq!(view.mark, Fixed::from_units(100));
        assert_eq!(view.index, Fixed::from_units(99));
        assert!(view.healthy);
    }

    #[test]
    fn validate_order_shape_enforces_ticks_and_steps() {
        let mut spec = spec();
        spec.qty_step = Fixed::from_raw(1_000_000_000_000);
        spec.min_order = Fixed::from_raw(1_000_000_000_000);
        spec.price_tick = Fixed::from_raw(10_000_000_000_000);
        let mut order = order(Fixed::from_units(100));
        order.volume = Fixed::from_raw(1_500_000_000_000);
        assert!(validate_order_shape(&spec, &order).is_err());
        order.volume = Fixed::from_raw(2_000_000_000_000);
        order.price = Fixed::from_units(100) + Fixed::from_raw(5_000_000_000_000);
        assert!(validate_order_shape(&spec, &order).is_err());
        order.price = Fixed::from_units(100);
        validate_order_shape(&spec, &order).unwrap();
    }

    #[test]
    fn required_hold_is_fee_only_for_reduce_only() {
        let spec = spec();
        let price: Fixed = "10000".parse().unwrap();
        let volume = Fixed::from_units(100);
        let full = required_hold(&spec, volume, price, 10, false).unwrap();
        let reduce_only = required_hold(&spec, volume, price, 10, true).unwrap();
        // 100 contracts × 100 / 10000 = 1 BTC notional: margin 0.1 at 10x,
        // worst-case fee 0.002 at the 0.2% taker rate.
        assert_eq!("0.102", full.to_string());
        assert_eq!("0.002", reduce_only.to_string());
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn delivery_enforcement_places_and_reads_against_the_ledger() {
        use std::collections::BTreeMap;

        use matchengine_delivery_ledger::DeliveryLogStore;
        use matchengine_delivery_ledger::DeliveryStateMachine;
        use matchengine_raft::order_book::SymbolConfig;
        use openraft::async_runtime::WatchReceiver;

        let dir = std::env::temp_dir().join(format!(
            "matchengine-bff-delivery-{}-{}",
            std::process::id(),
            now(),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let log = DeliveryLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true)
            .unwrap();
        let state = DeliveryStateMachine::open(dir.join("snapshot")).unwrap();
        let config = openraft::Config {
            cluster_name: "bff-delivery-flow".to_string(),
            election_timeout_min: 100,
            election_timeout_max: 200,
            heartbeat_interval: 50,
            ..Default::default()
        };
        let raft = openraft::Raft::new(
            1,
            Arc::new(config.validate().unwrap()),
            matchengine_delivery_ledger::network::NoopNetworkFactory,
            log,
            state.clone(),
        )
        .await
        .unwrap();
        raft.initialize(BTreeMap::from([(
            1,
            openraft::BasicNode::new("delivery-1"),
        )]))
        .await
        .unwrap();
        for _ in 0..200 {
            if raft.metrics().borrow_watched().current_leader == Some(1) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let api = matchengine_delivery_ledger::api::spawn(raft.clone(), state.clone())
            .await
            .unwrap();
        let client = DeliveryLedgerClient::connect_lazy_uri(&api.addr.to_string()).unwrap();
        let mut contract = spec();
        contract.base_asset = matchengine_delivery_ledger::types::asset_id("BTC");
        contract.quote_asset = matchengine_delivery_ledger::types::asset_id("USDT");
        contract.target = 1;
        assert!(
            client
                .submit(&DeliveryCommand::ConfigureContract {
                    spec: contract.clone(),
                })
                .await
                .unwrap()
                .is_ok()
        );
        let symbol = SymbolConfig::new(1, 2, 8).unwrap();
        let mut order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(50_000),
            Fixed::from_units(1),
            0,
        );
        order.symbol_id = 1;
        order.live = OrderType::Limit;
        order.maker_fee_rate = Fixed::ZERO;
        order.taker_fee_rate = Fixed::ZERO;
        assert!(
            client
                .submit(&DeliveryCommand::CreditCollateral {
                    transfer_id: 1,
                    user: 7,
                    asset: contract.base_asset,
                    amount: Fixed::from_units(1),
                })
                .await
                .unwrap()
                .is_ok()
        );
        let enforcement = DeliveryEnforcement::new(&api.addr.to_string(), None, 1, 1, 1).unwrap();
        let fee_rate = contract.maker_fee_rate.max(contract.taker_fee_rate);
        let economics = crate::freeze::estimate_delivery_contract_ticket_economics(
            &order,
            &symbol,
            None,
            contract.contract_multiplier,
            10,
            false,
            fee_rate,
        )
        .unwrap();
        let intent = enforcement
            .place_intent(7, Some("deliv-1"), &order, &economics, 10, false)
            .await
            .unwrap();
        assert_eq!(intent.state, DeliveryOrderState::PendingSubmit);
        let view = enforcement.order(intent.order_id).await.unwrap().unwrap();
        assert_eq!(view.order.user, 7);
        assert_eq!(view.order.instrument, 1);
        assert_eq!(view.order.volume, Fixed::from_units(1));
        assert_eq!(view.order.leverage, 10);
        let account = enforcement.account(7, contract.base_asset).await.unwrap();
        assert_eq!(account.held, economics.freeze.amount);
        assert_eq!(
            account.available,
            Fixed::from_units(1) - economics.freeze.amount
        );
        // Idempotent client key returns the same durable intent.
        let retry = enforcement
            .place_intent(7, Some("deliv-1"), &order, &economics, 10, false)
            .await
            .unwrap();
        assert_eq!(retry.order_id, intent.order_id);

        // Batch placement reserves both intents in one ledger SubmitBatch and
        // batch cancel records both cancels in one ledger entry.
        let batch = enforcement
            .place_intents_batch(&[
                DeliveryPlaceRequest {
                    user: 7,
                    client_order_id: Some("deliv-batch-1".to_string()),
                    order,
                    economics: economics.clone(),
                    leverage: 10,
                    reduce_only: false,
                },
                DeliveryPlaceRequest {
                    user: 7,
                    client_order_id: Some("deliv-batch-2".to_string()),
                    order,
                    economics: economics.clone(),
                    leverage: 10,
                    reduce_only: false,
                },
            ])
            .await
            .unwrap();
        assert_eq!(2, batch.len());
        let mut batch_ids = Vec::new();
        for (index, outcome) in batch.into_iter().enumerate() {
            let batch_intent = outcome.unwrap();
            assert_eq!(batch_intent.state, DeliveryOrderState::PendingSubmit);
            let view = enforcement
                .order(batch_intent.order_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(view.order.volume, Fixed::from_units(1));
            assert_eq!(
                view.client_order_id.as_deref(),
                Some(format!("deliv-batch-{}", index + 1).as_str())
            );
            batch_ids.push(batch_intent.order_id);
        }
        for outcome in enforcement.cancel_intents(&batch_ids).await.unwrap() {
            outcome.unwrap();
        }
        for order_id in &batch_ids {
            let view = enforcement.order(*order_id).await.unwrap().unwrap();
            assert!(view.order.cancel_pending);
        }

        let conditional = enforcement
            .place_conditional(
                7,
                Some("deliv-c-1"),
                &order,
                Fixed::from_units(50_000),
                perp_types::TriggerKind::TakeProfit,
                Fixed::from_units(55_000),
                10,
                false,
            )
            .await
            .unwrap();
        assert_eq!(conditional.state, DeliveryConditionalState::Pending);
        let rows = enforcement.conditionals(7, 16).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, conditional.order_id.to_string());
        assert_eq!(rows[0].instrument, 1);
        let stored = enforcement
            .conditional(conditional.order_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.trigger_price, Fixed::from_units(55_000));
        enforcement
            .cancel_conditional(conditional.order_id)
            .await
            .unwrap();
        let cancelled = enforcement
            .conditional(conditional.order_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cancelled.state, "cancelled");

        let transfer = enforcement
            .begin_transfer(
                77,
                7,
                Fixed::from_units(1) / Fixed::from_units(1_000),
                perp_types::BridgeDirection::Deposit,
            )
            .await
            .unwrap();
        assert_eq!(transfer.state, perp_types::BridgeState::Pending);

        api.shutdown().await;
        let _ = raft.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn delivery_batch_places_and_cancels_on_ledger_and_engine() {
        use std::collections::BTreeMap;

        use matchengine_delivery_ledger::DeliveryLogStore;
        use matchengine_delivery_ledger::DeliveryStateMachine;
        use matchengine_raft::MatchEngineTypeConfig;
        use matchengine_raft::StorageConfig;
        use matchengine_raft::build_match_engine_node;
        use matchengine_raft::client::MatchEngineClient;
        use matchengine_raft::default_raft_config;
        use matchengine_raft::order_book::FeeAssetPolicy;
        use matchengine_raft::order_book::SymbolConfig;
        use matchengine_raft::order_book::VolumeUnit;
        use openraft::async_runtime::WatchReceiver;

        use crate::freeze::Product;
        use crate::state::BatchCancelTicket;
        use crate::state::CancelTicket;
        use crate::state::DemoApp;
        use crate::state::OrderEntryMode;
        use crate::state::PlaceBatchTicket;
        use crate::state::PlaceTicket;
        use crate::state::TargetSpec;

        const ENGINE_ADDR: &str = "127.0.0.1:24991";
        const ENGINE_ID: u64 = 1;
        let dir = std::env::temp_dir().join(format!(
            "matchengine-bff-delivery-batch-{}-{}",
            std::process::id(),
            now(),
        ));
        let engine_dir = dir.join("engine");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&engine_dir).unwrap();
        let log = DeliveryLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true)
            .unwrap();
        let state = DeliveryStateMachine::open(dir.join("snapshot")).unwrap();
        let config = openraft::Config {
            cluster_name: "bff-delivery-batch".to_string(),
            election_timeout_min: 100,
            election_timeout_max: 200,
            heartbeat_interval: 50,
            ..Default::default()
        };
        let raft = openraft::Raft::new(
            1,
            Arc::new(config.validate().unwrap()),
            matchengine_delivery_ledger::network::NoopNetworkFactory,
            log,
            state.clone(),
        )
        .await
        .unwrap();
        raft.initialize(BTreeMap::from([(
            1,
            openraft::BasicNode::new("delivery-1"),
        )]))
        .await
        .unwrap();
        for _ in 0..200 {
            if raft.metrics().borrow_watched().current_leader == Some(1) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let api = matchengine_delivery_ledger::api::spawn(raft.clone(), state.clone())
            .await
            .unwrap();
        let client = DeliveryLedgerClient::connect_lazy_uri(&api.addr.to_string()).unwrap();

        let symbol = SymbolConfig::new(1, 2, 4)
            .unwrap()
            .with_fee_asset_policy(FeeAssetPolicy::Quote);
        let base = matchengine_ledger::types::asset_id(&symbol.base_asset.code);
        let quote = matchengine_ledger::types::asset_id(&symbol.quote_asset.code);
        let mut contract = spec();
        contract.base_asset = base;
        contract.quote_asset = quote;
        contract.target = 1;
        assert!(
            client
                .submit(&DeliveryCommand::ConfigureContract {
                    spec: contract.clone(),
                })
                .await
                .unwrap()
                .is_ok()
        );
        assert!(
            client
                .submit(&DeliveryCommand::CreditCollateral {
                    transfer_id: 1,
                    user: 7,
                    asset: base,
                    amount: Fixed::from_units(1),
                })
                .await
                .unwrap()
                .is_ok()
        );

        let engine = build_match_engine_node(
            ENGINE_ID,
            ENGINE_ADDR.to_string(),
            default_raft_config(),
            StorageConfig::new(&engine_dir).with_instance_prefix("bff-delivery-batch"),
        )
        .await
        .unwrap();
        let engine_client =
            MatchEngineClient::<MatchEngineTypeConfig>::new(ENGINE_ID, ENGINE_ADDR.to_string());
        engine_client.init().await.unwrap().unwrap();
        for _ in 0..200 {
            if let Ok(metrics) = engine_client.metrics().await
                && metrics.current_leader == Some(ENGINE_ID)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        engine_client
            .provision_symbol(symbol.clone())
            .await
            .unwrap()
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;

        let target_spec = TargetSpec {
            id: "btcusd-270326".to_string(),
            label: "BTCUSD".to_string(),
            engine: ENGINE_ADDR.to_string(),
            engine_id: ENGINE_ID,
            product: Product::Delivery,
            phase: String::new(),
            chain_revision: 0,
            group: String::new(),
            engine_members: Vec::new(),
            ledger_addr: None,
            ledger_target: None,
            ledger_shards: Vec::new(),
            order_entry: Some(OrderEntryMode::Inline),
            perp_ledger_addr: None,
            perp_ledger_shards: Vec::new(),
            projection_stream: None,
            perp_projection_stream: None,
            perp_instrument: None,
            perp_target: None,
            perp_mark_addr: None,
            delivery_ledger_addr: Some(api.addr.to_string()),
            delivery_ledger_shards: Vec::new(),
            delivery_contract: Some(1),
            delivery_target: Some(1),
            delivery_mark_addr: None,
            delivery_expiry_ts: Some(contract.expiry_ts),
            delivery_last_trade_ts: Some(contract.last_trade_ts),
            delivery_settlement_ts: Some(contract.settlement_ts),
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

            market_hours: None,
        };
        let app =
            DemoApp::new_with_config(vec![target_spec], OrderEntryMode::Inline, Duration::ZERO);
        let ticket = |client_order_id: &str| PlaceTicket {
            side: OrderSide::Buy,
            user_id: 7,
            target: "btcusd-270326".to_string(),
            leverage: Some(10),
            order_type: OrderType::Limit,
            tif: "GTC".to_string(),
            price: Some(Fixed::from_units(50_000)),
            volume: Fixed::from_units(1),
            volume_unit: VolumeUnit::Base,
            post_only: false,
            reduce_only: false,
            stop_price: None,
            display_volume: None,
            expiry_ms: None,
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            client_order_id: Some(client_order_id.to_string()),
            wait_ms: None,
        };
        let batch = app
            .place_batch(PlaceBatchTicket {
                orders: vec![ticket("deliv-batch-1"), ticket("deliv-batch-2")],
            })
            .await
            .unwrap();
        assert_eq!(2, batch.results.len());
        let mut ids = Vec::new();
        let mut sequences = Vec::new();
        for (index, item) in batch.results.iter().enumerate() {
            assert!(item.result.error.is_none(), "{:?}", item.result.error);
            assert_eq!(item.result.product, Product::Delivery);
            assert_eq!(item.result.state.as_deref(), Some("open"));
            let sequence = item.result.sequence.expect("inline batch binds sequence");
            let intent_id: u128 = item.intent_id.parse().unwrap();
            let view = client.order(intent_id).await.unwrap().unwrap();
            assert_eq!(view.order.engine_sequence, Some(sequence));
            assert_eq!(
                view.client_order_id.as_deref(),
                Some(format!("deliv-batch-{}", index + 1).as_str())
            );
            ids.push(intent_id);
            sequences.push(sequence);
        }
        let orders: Vec<Order> = serde_json::from_str(
            &engine_client
                .read(&"orderbook_orders".to_string())
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(2, orders.len(), "{orders:?}");
        assert!(
            sequences
                .iter()
                .all(|sequence| orders.iter().any(|order| order.sequence == *sequence))
        );
        let held = client.account(7, base).await.unwrap().held;
        assert!(held > Fixed::ZERO);

        let cancels = app
            .cancel_batch(BatchCancelTicket {
                orders: sequences
                    .iter()
                    .map(|sequence| CancelTicket {
                        user_id: 7,
                        target: "btcusd-270326".to_string(),
                        side: OrderSide::Buy,
                        price: Fixed::from_units(50_000),
                        sequence: *sequence,
                        wait_ms: Some(500),
                    })
                    .collect(),
            })
            .await
            .unwrap();
        assert_eq!(2, cancels.results.len());
        for item in &cancels.results {
            assert!(item.result.error.is_none(), "{:?}", item.result.error);
        }
        let orders: Vec<Order> = serde_json::from_str(
            &engine_client
                .read(&"orderbook_orders".to_string())
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(orders.is_empty(), "{orders:?}");
        for intent_id in &ids {
            let view = client.order(*intent_id).await.unwrap().unwrap();
            assert!(
                view.order.state.is_terminal(),
                "delivery cancel left {:?}",
                view.order.state
            );
        }
        assert_eq!(client.account(7, base).await.unwrap().held, Fixed::ZERO);

        api.shutdown().await;
        let _ = engine.shutdown().await;
        let _ = raft.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
