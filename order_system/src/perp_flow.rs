//! Perp-ledger integration for the BFF.
//!
//! The BFF serves spot and perpetual targets from one process. A spot target
//! keeps using `LedgerEnforcement`; a perpetual target uses this module to
//! reserve margin and create a durable `PlacePerpIntent` before the engine
//! write. The perp ledger owns perp collateral, positions and the order
//! outbox; the spot ledger is untouched.
//!
//! Until the standalone perp dispatcher lands, the BFF performs the engine
//! write inline and then binds/rejects the perp intent. This is the same
//! migration shape as the spot inline path and is explicit in the target's
//! `orderEntry` reporting.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use actix_web::http::StatusCode;

use matchengine_perp_ledger::client::ClientError as PerpClientError;
use matchengine_perp_ledger::client::PerpLedgerClient;
use matchengine_perp_ledger::mark::MarkView;
use matchengine_perp_ledger::types::AccountView;
use matchengine_perp_ledger::types::BridgeDirection;
use matchengine_perp_ledger::types::BridgeTransfer;
use matchengine_perp_ledger::types::ConditionalOrderView;
use matchengine_perp_ledger::types::InstrumentRiskView;
use matchengine_perp_ledger::types::InstrumentSpec;
use matchengine_perp_ledger::types::OrderIntent;
use matchengine_perp_ledger::types::OrderState;
use matchengine_perp_ledger::types::OrderView;
use matchengine_perp_ledger::types::OutboxKind;
use matchengine_perp_ledger::types::OutboxState;
use matchengine_perp_ledger::types::PerpCommand;
use matchengine_perp_ledger::types::PerpErrorCode;
use matchengine_perp_ledger::types::PerpOutcome;
use matchengine_perp_ledger::types::PerpResponse;
use matchengine_perp_ledger::types::PositionView;
use matchengine_perp_ledger::types::TriggerKind;
use matchengine_perp_ledger::types::TriggerSource;
use matchengine_perp_ledger::types::WaitOrder;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;

use crate::freeze::OrderEconomics;
use crate::routing::RoutedClient;
use crate::routing::ShardEndpoint;
use crate::state::ApiError;

/// Reject an order that cannot satisfy the engine's symbol precision rules
/// before it reserves margin or creates a durable intent.
///
/// The engine rejects a volume or price outside the instrument's `qty_step` /
/// `price_tick` as `invalid_order`. Without this check the BFF would return a
/// `202`, the dispatcher would submit the order, and the intent would end up
/// `rejected` with no useful reason. The check runs for reduce-only orders too:
/// de-risking still has to use a valid engine shape.
pub(crate) fn validate_order_shape(spec: &InstrumentSpec, order: &Order) -> Result<(), ApiError> {
    if order.volume <= Fixed::ZERO {
        return Err(ApiError::bad_request("perp volume must be positive"));
    }
    if order.volume < spec.qty_step {
        return Err(ApiError::bad_request(format!(
            "perp volume {} is below the {} minimum quantity step",
            order.volume, spec.qty_step
        )));
    }
    if !order.volume.is_multiple_of(spec.qty_step) {
        return Err(ApiError::bad_request(format!(
            "perp volume {} must be a multiple of the {} quantity step",
            order.volume, spec.qty_step
        )));
    }
    if order.price > Fixed::ZERO && !order.price.is_multiple_of(spec.price_tick) {
        return Err(ApiError::bad_request(format!(
            "perp price {} must be a multiple of the {} price tick",
            order.price, spec.price_tick
        )));
    }
    Ok(())
}

/// One independent price source used to cross-check the engine's book.
///
/// The live mark is an off-ledger observation. The BFF reads it before a
/// risk-increasing placement so an unhealthy or stale index halts new risk and
/// a limit price outside the instrument's band is rejected with `400` before
/// any ledger or engine write.
/// Size the amended remaining hold from the live reserve when available.
/// The ledger still validates the initial-margin floor. Returns `None` on
/// overflow or invalid leverage/price terms.
pub(crate) fn amended_hold_amount(
    spec: &InstrumentSpec,
    intent: &OrderIntent,
    new_price: Fixed,
    new_open_volume: Fixed,
    remaining_hold: Option<Fixed>,
) -> Option<Fixed> {
    let new_notional = new_price.checked_mul(new_open_volume)?;
    let new_required = spec.initial_margin(new_notional, intent.leverage)?;
    let current_open = intent.open_volume();
    let current_required = intent
        .price
        .checked_mul(current_open)
        .and_then(|notional| spec.initial_margin(notional, intent.leverage));
    let scale = match (remaining_hold, current_required) {
        (Some(remaining), Some(required)) if remaining > Fixed::ZERO && required > Fixed::ZERO => {
            remaining.checked_div(required)?
        }
        _ => {
            // An older voter without the `hold` read, or a fully consumed
            // hold: recompute the placement reserve directly from the order's
            // fee rate instead of scaling the original hold by a smaller open
            // volume.
            let order = &intent.engine_order;
            let can_rest = order.live == matchengine_raft::order_book::OrderType::Limit
                && !order.is_stop()
                && !order.tif.is_immediate();
            let fee_rate = if can_rest {
                order
                    .maker_fee_rate
                    .max(order.taker_fee_rate)
                    .max(Fixed::ZERO)
            } else {
                order.taker_fee_rate.max(Fixed::ZERO)
            };
            let new_fee = new_notional.checked_mul(fee_rate)?;
            let fallback = new_required.saturating_add(new_fee);
            return Some(fallback.max(new_required).max(Fixed::from_raw(1)));
        }
    };
    let new_hold = new_required.checked_mul(scale)?;
    Some(new_hold.max(new_required).max(Fixed::from_raw(1)))
}

/// Cache window for a successful mark HTTP read. The risk check still
/// revalidates health, timestamp freshness, positive mark and price band on
/// every order with the current clock; errors and 404s are never cached, and
/// the ledger repeats its authoritative gate on reservation.
const MARK_CACHE_TTL: Duration = Duration::from_millis(50);

pub struct MarkClient {
    base: String,
    http: reqwest::Client,
    cache: tokio::sync::Mutex<Option<(u32, Instant, MarkView)>>,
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
            .map_err(|error| ApiError::decode(format!("mark client: {error}")))?;
        Ok(Self {
            base,
            http,
            cache: tokio::sync::Mutex::new(None),
        })
    }

    /// Latest published mark for `instrument`, or `None` before the first
    /// observation. A transport failure is a hard error: a BFF must not guess
    /// a mark when the index service is unreachable. Successful views are
    /// cached for `MARK_CACHE_TTL` under the per-client lock so concurrent
    /// guards coalesce and sequential guards reuse a sub-50 ms observation.
    pub async fn view(&self, instrument: u32) -> Result<Option<MarkView>, ApiError> {
        let mut cache = self.cache.lock().await;
        if let Some((cached, fetched_at, view)) = cache.as_ref()
            && *cached == instrument
            && fetched_at.elapsed() < MARK_CACHE_TTL
        {
            return Ok(Some(view.clone()));
        }
        *cache = None;
        let response = self
            .http
            .get(format!("{}/v1/mark/{instrument}", self.base))
            .send()
            .await
            .map_err(|error| {
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "perp_mark_unavailable",
                    format!("mark service: {error}"),
                )
            })?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "perp_mark_unavailable",
                format!("mark service returned {}", response.status()),
            ));
        }
        let view = response
            .json::<MarkView>()
            .await
            .map_err(|error| ApiError::decode(format!("decode mark service response: {error}")))?;
        *cache = Some((instrument, Instant::now(), view.clone()));
        Ok(Some(view))
    }
}

const USER_STATE_CACHE_TTL: Duration = Duration::from_millis(1_000);
const USER_STATE_CACHE_MAX_USERS: usize = 4_096;
/// A perp instrument spec is written once by `ConfigureInstrument` and the
/// ledger rejects duplicates; cache it briefly so placements do not repeat the
/// same ledger read. The ledger still validates the order/hold against its spec.
const INSTRUMENT_CACHE_TTL: Duration = Duration::from_millis(1_000);

pub struct PerpEnforcement {
    clients: RoutedClient<PerpLedgerClient>,
    mark: Option<MarkClient>,
    target: u64,
    instrument: u32,
    engine_id: u64,
    next_id: AtomicU64,
    order_shards: std::sync::Mutex<HashMap<u128, usize>>,
    /// Per-user poll cache. One `GetUserState` RPC per user per second backs
    /// `/state`, `/assets`, `/perp/positions`, `/perp/conditionals` and the
    /// wallet transfer history.
    user_state_cache:
        tokio::sync::Mutex<HashMap<u64, (Instant, matchengine_perp_ledger::types::UserStateView)>>,
    /// One async lock per user coalesces `/state` and `/assets` polls that
    /// arrive together into one ledger RPC.
    user_state_locks: tokio::sync::Mutex<HashMap<u64, Arc<tokio::sync::Mutex<()>>>>,
    /// Single-flight map for authoritative `/state` reads. Concurrent polls
    /// for one user share one ledger RPC instead of fanning out.
    user_state_flights:
        crate::poll::UserStateFlights<matchengine_perp_ledger::types::UserStateView>,
    /// Cached replicated instrument specification and fetch time.
    instrument_cache: tokio::sync::Mutex<Option<(Instant, InstrumentSpec)>>,
}

type PerpSubmitWaitItem = (usize, u128, Instant, Option<OrderView>);
type PerpSubmitWaitGroups = std::collections::BTreeMap<usize, Vec<PerpSubmitWaitItem>>;

#[derive(Debug, Clone, Copy)]
pub struct PerpIntent {
    pub order_id: u128,
    pub state: OrderState,
}

/// One validated perp placement waiting for its ledger reservation. The BFF
/// builds the complete set first so a malformed ticket fails the whole batch
/// before any hold is reserved.
#[derive(Debug, Clone)]
pub struct PerpPlaceRequest {
    pub user: u64,
    pub client_order_id: Option<String>,
    pub order: Order,
    pub economics: OrderEconomics,
    pub leverage: u32,
    pub reduce_only: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct ConditionalIntent {
    pub order_id: u128,
    pub state: matchengine_perp_ledger::types::ConditionalState,
}

impl PerpEnforcement {
    pub fn new(
        addr: &str,
        mark_addr: Option<&str>,
        target: u64,
        instrument: u32,
        engine_id: u64,
    ) -> Result<Self, ApiError> {
        let client = crate::grpc_runtime::enter(|| PerpLedgerClient::connect_lazy_uri(addr))
            .map_err(|error| ApiError::decode(format!("perp ledger client: {error}")))?;
        let mark = mark_addr.map(MarkClient::new).transpose()?;
        Ok(Self::with_clients(
            RoutedClient::single(client),
            mark,
            target,
            instrument,
            engine_id,
        ))
    }

    pub fn new_routed(
        shards: &[ShardEndpoint],
        mark_addr: Option<&str>,
        target: u64,
        instrument: u32,
        engine_id: u64,
    ) -> Result<Self, ApiError> {
        let clients = RoutedClient::from_endpoints(shards, |addr| {
            crate::grpc_runtime::enter(|| PerpLedgerClient::connect_lazy_uri(addr))
                .map_err(|error| ApiError::decode(format!("perp ledger client: {error}")))
        })?;
        let mark = mark_addr.map(MarkClient::new).transpose()?;
        Ok(Self::with_clients(
            clients, mark, target, instrument, engine_id,
        ))
    }

    fn with_clients(
        clients: RoutedClient<PerpLedgerClient>,
        mark: Option<MarkClient>,
        target: u64,
        instrument: u32,
        engine_id: u64,
    ) -> Self {
        Self {
            clients,
            mark,
            target,
            instrument,
            engine_id,
            next_id: AtomicU64::new(1),
            order_shards: std::sync::Mutex::new(HashMap::new()),
            user_state_cache: tokio::sync::Mutex::new(HashMap::new()),
            user_state_locks: tokio::sync::Mutex::new(HashMap::new()),
            user_state_flights: crate::poll::new_user_state_flights(),
            instrument_cache: tokio::sync::Mutex::new(None),
        }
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

    async fn locate_order(&self, order_id: u128) -> Result<Option<(usize, OrderView)>, ApiError> {
        if let Some(index) = self.cached_order_shard(order_id) {
            let view = self
                .clients
                .client_at(index)
                .order(order_id)
                .await
                .map_err(perp_client_error)?;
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
                .map_err(perp_client_error)?
            {
                self.remember_order(order_id, index);
                return Ok(Some((index, view)));
            }
        }
        Ok(None)
    }

    async fn order_shard_or_primary(&self, order_id: u128) -> Result<usize, ApiError> {
        if let Some(index) = self.cached_order_shard(order_id) {
            return Ok(index);
        }
        Ok(self
            .locate_order(order_id)
            .await?
            .map_or(0, |(index, _)| index))
    }

    async fn locate_conditional(
        &self,
        order_id: u128,
    ) -> Result<Option<(usize, ConditionalOrderView)>, ApiError> {
        if let Some(index) = self.cached_order_shard(order_id) {
            let view = self
                .clients
                .client_at(index)
                .conditional(order_id)
                .await
                .map_err(perp_client_error)?;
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
                .map_err(perp_client_error)?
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

    /// Pre-trade risk gate for a risk-increasing order.
    ///
    /// Reduce-only orders skip the gate: de-risking must remain possible while
    /// the index is stale. Market orders carry no limit price, so only the
    /// fill-path engine checks apply; the band is a limit-order guard.
    pub async fn guard_order(
        &self,
        spec: &InstrumentSpec,
        order: &Order,
        reduce_only: bool,
    ) -> Result<(), ApiError> {
        if reduce_only {
            return Ok(());
        }
        let Some(mark) = self.mark.as_ref() else {
            return Ok(());
        };
        let Some(view) = mark.view(self.instrument).await? else {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "perp_mark_unavailable",
                "the index/mark service has not published a mark yet",
            ));
        };
        if !view.healthy {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "perp_mark_unhealthy",
                format!(
                    "perp mark is unhealthy, new risk is halted: {}",
                    view.reason
                ),
            ));
        }
        if !view.fresh_at(now_ms(), spec.max_mark_age_ms) {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "perp_mark_stale",
                format!(
                    "perp mark is older than {} ms, new risk is halted",
                    spec.max_mark_age_ms
                ),
            ));
        }
        if view.mark <= Fixed::ZERO {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "perp_mark_unhealthy",
                "perp mark is not positive",
            ));
        }
        if order.price > Fixed::ZERO {
            let deviation_bps =
                (order.price - view.mark).abs().raw().saturating_mul(10_000) / view.mark.raw();
            if deviation_bps > i128::from(spec.price_band_bps) {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "perp_price_band",
                    format!(
                        "perp limit price {} is {} bps from mark {}, outside the {} bps band",
                        order.price, deviation_bps, view.mark, spec.price_band_bps
                    ),
                ));
            }
        }
        Ok(())
    }

    pub fn instrument_id(&self) -> u32 {
        self.instrument
    }

    pub fn target(&self) -> u64 {
        self.target
    }

    /// Replicated perp target close-only gate for the BFF phase overlay
    /// (#63h). `Err` carries the tonic code so `Unimplemented` keeps the
    /// static catalog phase and transport failures report `unavailable`.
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
                Err(matchengine_perp_ledger::client::ClientError::Status(status)) => {
                    return Err(status.code());
                }
                Err(_) => return Err(tonic::Code::Unavailable),
            }
        }
        Ok(first)
    }

    /// Build the `PlacePerpIntent` command without submitting it so a batch
    /// can reserve every intent in one ledger `SubmitBatch` entry.
    fn build_place_command(
        &self,
        user: u64,
        client_order_id: Option<&str>,
        order: &Order,
        economics: &OrderEconomics,
        leverage: u32,
        reduce_only: bool,
    ) -> Result<(u128, PerpCommand), ApiError> {
        // A reduce-only order posts no initial margin. Hold only its estimated
        // quote fee so a fill cannot overdraw the free balance.
        let hold_amount = if reduce_only {
            economics
                .perpetual
                .as_ref()
                .map_or(Fixed::ZERO, |terms| terms.fee.amount)
        } else {
            economics.freeze.amount
        };
        if !reduce_only && hold_amount <= Fixed::ZERO {
            return Err(ApiError::bad_request(
                "perp margin estimate must be positive",
            ));
        }
        let price = if order.price > Fixed::ZERO {
            order.price
        } else if economics.freeze.reference_price > Fixed::ZERO {
            economics.freeze.reference_price
        } else {
            return Err(ApiError::bad_request(
                "perp placement needs a positive limit or protection price",
            ));
        };
        let order_id = self.new_order_id();
        let client_key = client_order_id.map_or(order_id, |client_order_id| {
            matchengine_perp_ledger::client::client_key(user, self.target, client_order_id)
        });
        let command = if let Some(raw) = client_order_id.filter(|raw| !raw.is_empty()) {
            PerpCommand::PlacePerpIntentWithClientOrderId {
                order_id,
                client_key,
                user,
                instrument: self.instrument,
                side: perp_side(order.side),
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
            PerpCommand::PlacePerpIntent {
                order_id,
                client_key,
                user,
                instrument: self.instrument,
                side: perp_side(order.side),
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
        response: PerpResponse,
        index: usize,
    ) -> Result<PerpIntent, ApiError> {
        match response.outcome {
            PerpOutcome::Intent {
                order_id, state, ..
            } => {
                self.remember_order(order_id, index);
                Ok(PerpIntent { order_id, state })
            }
            PerpOutcome::Rejected { code } => Err(perp_error(code)),
            other => Err(ApiError::decode(format!(
                "unexpected perp PlacePerpIntent response: {other:?}"
            ))),
        }
    }

    /// Reserve every perp intent in one ledger `SubmitBatch` per user shard.
    /// Responses stay in request order; per-command rejections are returned in
    /// place so the caller can release the successful reservations atomically.
    pub async fn place_intents_batch(
        &self,
        requests: &[PerpPlaceRequest],
    ) -> Result<Vec<Result<PerpIntent, ApiError>>, ApiError> {
        let mut groups: std::collections::BTreeMap<usize, Vec<(usize, u64, PerpCommand)>> =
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
            groups
                .entry(index)
                .or_default()
                .push((position, request.user, command));
        }
        let mut results: Vec<Option<Result<PerpIntent, ApiError>>> =
            (0..requests.len()).map(|_| None).collect();
        for (index, group) in groups {
            let commands: Vec<PerpCommand> = group
                .iter()
                .map(|(_, _, command)| command.clone())
                .collect();
            let responses = self
                .clients
                .client_at(index)
                .submit_batch(&commands)
                .await
                .map_err(perp_client_error)?;
            if responses.len() != group.len() {
                return Err(ApiError::decode(format!(
                    "perp ledger batch returned {} responses for {} commands",
                    responses.len(),
                    group.len()
                )));
            }
            for ((position, _, _), response) in group.into_iter().zip(responses) {
                results[position] = Some(self.intent_from_response(response, index));
            }
        }
        Ok(results
            .into_iter()
            .map(|result| result.unwrap_or_else(|| Err(ApiError::decode("missing response"))))
            .collect())
    }

    /// Reserve isolated margin and create the durable perp intent. Idempotent
    /// by `(user, target, client_order_id)`.
    pub async fn place_intent(
        &self,
        user: u64,
        client_order_id: Option<&str>,
        order: &Order,
        economics: &OrderEconomics,
        leverage: u32,
        reduce_only: bool,
    ) -> Result<PerpIntent, ApiError> {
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
            .submit(&command)
            .await
            .map_err(perp_client_error)?;
        self.intent_from_response(response, index)
    }

    /// Reserve the conditional's hold and create a durable mark-price TP/SL
    /// record. The mark trigger worker submits the engine order when the mark
    /// crosses; the BFF performs no engine write now.
    #[allow(clippy::too_many_arguments)]
    pub async fn place_conditional(
        &self,
        user: u64,
        client_order_id: Option<&str>,
        order: &Order,
        reference_price: Fixed,
        trigger_kind: TriggerKind,
        trigger_price: Fixed,
        leverage: u32,
        reduce_only: bool,
    ) -> Result<ConditionalIntent, ApiError> {
        if trigger_price <= Fixed::ZERO {
            return Err(ApiError::bad_request(
                "conditional trigger price must be positive",
            ));
        }
        let order_id = self.new_order_id();
        let client_key = client_order_id.map_or(order_id, |client_order_id| {
            matchengine_perp_ledger::client::client_key(user, self.target, client_order_id)
        });
        let index = self.clients.index_for_user(user)?;
        let response = self
            .clients
            .client_at(index)
            .place_conditional(PerpCommand::PlacePerpConditional {
                order_id,
                client_key,
                user,
                instrument: self.instrument,
                side: perp_side(order.side),
                price: reference_price,
                volume: order.volume,
                leverage,
                reduce_only,
                trigger_kind,
                trigger_price,
                trigger_source: TriggerSource::Mark,
                engine_order: *order,
            })
            .await
            .map_err(perp_client_error)?;
        match response.outcome {
            PerpOutcome::Conditional {
                order_id, state, ..
            } => {
                self.remember_order(order_id, index);
                Ok(ConditionalIntent { order_id, state })
            }
            PerpOutcome::Rejected { code } => Err(perp_error(code)),
            other => Err(ApiError::decode(format!(
                "unexpected perp PlacePerpConditional response: {other:?}"
            ))),
        }
    }

    pub async fn conditional(
        &self,
        order_id: u128,
    ) -> Result<Option<ConditionalOrderView>, ApiError> {
        Ok(self
            .locate_conditional(order_id)
            .await?
            .map(|(_, view)| view))
    }

    pub async fn conditionals(
        &self,
        user: u64,
        limit: usize,
    ) -> Result<Vec<ConditionalOrderView>, ApiError> {
        let asset = self
            .instrument()
            .await?
            .ok_or_else(|| ApiError::bad_request("perp instrument is not configured"))?
            .quote_asset;
        let mut rows = self.user_state(user, asset).await?.conditionals;
        rows.truncate(limit.clamp(1, 256));
        Ok(rows)
    }

    pub async fn cancel_conditional(&self, order_id: u128) -> Result<(), ApiError> {
        let index = self.conditional_shard_or_primary(order_id).await?;
        self.expect_ok(
            self.clients
                .client_at(index)
                .cancel_conditional(order_id)
                .await,
            "CancelPerpConditional",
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
            "BindPerpOrder",
        )
        .await
    }

    pub async fn reject(&self, order_id: u128) -> Result<(), ApiError> {
        let index = self.order_shard_or_primary(order_id).await?;
        self.expect_ok(
            self.clients.client_at(index).reject(order_id).await,
            "RejectPerpOrder",
        )
        .await
    }

    pub async fn cancel_intent(&self, order_id: u128) -> Result<(), ApiError> {
        let index = self.order_shard_or_primary(order_id).await?;
        self.expect_ok(
            self.clients.client_at(index).cancel_intent(order_id).await,
            "CancelPerpIntent",
        )
        .await
    }

    /// Reserve the amended margin delta and create the durable amend outbox
    /// record. The dispatcher writes the engine amend; the ingestor confirms
    /// the replicated Amended event.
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
            "AmendPerpIntent",
        )
        .await
    }

    /// Preserve the existing fee/price-improvement reserve ratio when sizing
    /// the amended hold. The ledger still validates the required initial
    /// margin.
    ///
    /// The ratio is taken from the live remaining hold, not `OrderIntent`'s
    /// original `hold_amount`: partial fills consume `holds[hold_id]`, while
    /// `order.hold_amount` keeps the full original reserve until a later
    /// confirmation. Dividing that stale amount by the now-smaller open
    /// volume inflated every amend after a partial fill and duplicated locked
    /// collateral under requote storms.
    pub async fn amended_hold(
        &self,
        intent: &OrderIntent,
        new_price: Fixed,
        new_open_volume: Fixed,
    ) -> Result<Fixed, ApiError> {
        let spec = self
            .instrument()
            .await?
            .ok_or_else(|| ApiError::bad_request("perp instrument is not configured"))?;
        let client = self.clients.for_user(intent.user)?;
        let remaining_hold = match client.hold_remaining(intent.hold_id).await {
            Ok(remaining) => remaining,
            Err(PerpClientError::Status(status))
                if status.code() == tonic::Code::InvalidArgument =>
            {
                // An older voter does not expose the additive `hold` key.
                None
            }
            Err(error) => return Err(perp_client_error(error)),
        };
        amended_hold_amount(&spec, intent, new_price, new_open_volume, remaining_hold)
            .ok_or_else(|| ApiError::bad_request("invalid amended perp margin terms"))
    }

    pub async fn cancel_order(&self, order_id: u128) -> Result<(), ApiError> {
        let index = self.order_shard_or_primary(order_id).await?;
        self.expect_ok(
            self.clients.client_at(index).cancel_order(order_id).await,
            "CancelPerpOrder",
        )
        .await
    }

    pub async fn order(&self, order_id: u128) -> Result<Option<OrderView>, ApiError> {
        Ok(self.locate_order(order_id).await?.map(|(_, view)| view))
    }

    pub async fn order_by_sequence(&self, sequence: u64) -> Result<Option<OrderView>, ApiError> {
        for (index, route) in self.clients.routes().iter().enumerate() {
            if let Some(view) = route
                .client
                .order_by_sequence(self.target, sequence)
                .await
                .map_err(perp_client_error)?
            {
                self.remember_order(view.order.id, index);
                return Ok(Some(view));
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
    ) -> Result<Option<OrderView>, ApiError> {
        if let Ok(index) = self.clients.index_for_user(user)
            && let Some(view) = self
                .clients
                .client_at(index)
                .order_by_sequence(self.target, sequence)
                .await
                .map_err(perp_client_error)?
        {
            self.remember_order(view.order.id, index);
            return Ok(Some(view));
        }
        self.order_by_sequence(sequence).await
    }

    pub async fn find_by_client_key(
        &self,
        user: u64,
        client_order_id: &str,
    ) -> Result<Option<OrderView>, ApiError> {
        let key = matchengine_perp_ledger::client::client_key(user, self.target, client_order_id);
        self.clients
            .for_user(user)?
            .order_by_client_key(user, key)
            .await
            .map_err(perp_client_error)
    }

    /// Bounded wait for the perp dispatcher to bind or reject a newly placed
    /// intent through the ledger applied-sequence watch.
    pub async fn wait_for_submit(
        &self,
        order_id: u128,
        timeout: Duration,
    ) -> Result<Option<OrderView>, ApiError> {
        let index = self.wait_order_shard(order_id).await?;
        let wait = WaitOrder {
            order_id,
            kind: OutboxKind::Submit,
            wait_ms: crate::poll::wait_millis(timeout),
        };
        match self
            .clients
            .client_at(index)
            .wait_orders(std::slice::from_ref(&wait))
            .await
        {
            Ok(views) => Ok(views.into_iter().next().flatten()),
            Err(PerpClientError::Status(status)) if status.code() == tonic::Code::Unimplemented => {
                self.wait_for_submit_polling(order_id, timeout).await
            }
            Err(error) => Err(perp_client_error(error)),
        }
    }

    async fn wait_for_submit_polling(
        &self,
        order_id: u128,
        timeout: Duration,
    ) -> Result<Option<OrderView>, ApiError> {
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

    /// Bounded wait for a perp cancel to settle through the ledger's
    /// applied-sequence watch. A rejected engine cancel clears `cancel_pending`
    /// and marks the cancel outbox `Dead`, so the wait returns the live order
    /// instead of hanging until the deadline.
    pub async fn wait_for_cancel(
        &self,
        order_id: u128,
        timeout: Duration,
    ) -> Result<OrderView, ApiError> {
        let index = self.wait_order_shard(order_id).await?;
        let wait = WaitOrder {
            order_id,
            kind: OutboxKind::Cancel,
            wait_ms: crate::poll::wait_millis(timeout),
        };
        match self
            .clients
            .client_at(index)
            .wait_orders(std::slice::from_ref(&wait))
            .await
        {
            Ok(views) => match views.into_iter().next().flatten() {
                Some(view) => Ok(view),
                None => Err(ApiError::new(
                    StatusCode::NOT_FOUND,
                    "order_not_found",
                    format!("no perp order for intent {order_id}"),
                )),
            },
            Err(PerpClientError::Status(status)) if status.code() == tonic::Code::Unimplemented => {
                self.wait_for_cancel_polling(order_id, timeout).await
            }
            Err(error) => Err(perp_client_error(error)),
        }
    }

    async fn wait_for_cancel_polling(
        &self,
        order_id: u128,
        timeout: Duration,
    ) -> Result<OrderView, ApiError> {
        let deadline = Instant::now() + timeout;
        let mut attempt = 0usize;
        loop {
            let view = self.order(order_id).await?.ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "order_not_found",
                    format!("no perp order for intent {order_id}"),
                )
            })?;
            let settled = view.order.state.is_terminal()
                || (!view.order.cancel_pending && view.cancel != Some(OutboxState::Pending));
            if settled || Instant::now() >= deadline {
                return Ok(view);
            }
            tokio::time::sleep(crate::poll::wait_delay(attempt)).await;
            attempt += 1;
        }
    }

    /// Bounded wait for a perp amend to confirm, reject or reach terminal.
    pub async fn wait_for_amend(
        &self,
        order_id: u128,
        timeout: Duration,
    ) -> Result<OrderView, ApiError> {
        let index = self.wait_order_shard(order_id).await?;
        let wait = WaitOrder {
            order_id,
            kind: OutboxKind::Amend,
            wait_ms: crate::poll::wait_millis(timeout),
        };
        match self
            .clients
            .client_at(index)
            .wait_orders(std::slice::from_ref(&wait))
            .await
        {
            Ok(views) => match views.into_iter().next().flatten() {
                Some(view) => Ok(view),
                None => Err(ApiError::new(
                    StatusCode::NOT_FOUND,
                    "order_not_found",
                    format!("no perp order for intent {order_id}"),
                )),
            },
            Err(PerpClientError::Status(status)) if status.code() == tonic::Code::Unimplemented => {
                self.wait_for_amend_polling(order_id, timeout).await
            }
            Err(error) => Err(perp_client_error(error)),
        }
    }

    async fn wait_for_amend_polling(
        &self,
        order_id: u128,
        timeout: Duration,
    ) -> Result<OrderView, ApiError> {
        let deadline = Instant::now() + timeout;
        let mut attempt = 0usize;
        loop {
            let view = self.order(order_id).await?.ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "order_not_found",
                    format!("no perp order for intent {order_id}"),
                )
            })?;
            let settled = view.order.state.is_terminal()
                || view.order.pending_amend.is_none()
                || view.amend == Some(OutboxState::Dead);
            if settled || Instant::now() >= deadline {
                return Ok(view);
            }
            tokio::time::sleep(crate::poll::wait_delay(attempt)).await;
            attempt += 1;
        }
    }

    /// Resolve an engine sequence even after the order became terminal (the
    /// ledger drops its live sequence mapping, but the router binding log and
    /// terminal order row remain readable for the private-stream projector).
    pub async fn order_for_sequence(&self, sequence: u64) -> Result<Option<OrderView>, ApiError> {
        for (index, route) in self.clients.routes().iter().enumerate() {
            if let Some(view) = route
                .client
                .order_by_sequence(self.target, sequence)
                .await
                .map_err(perp_client_error)?
            {
                self.remember_order(view.order.id, index);
                return Ok(Some(view));
            }
            if let Some(binding) = route
                .client
                .binding(self.target, sequence)
                .await
                .map_err(perp_client_error)?
            {
                return route
                    .client
                    .order(binding.order_id)
                    .await
                    .map_err(perp_client_error);
            }
        }
        Ok(None)
    }

    /// One coherent per-user read, cached for the BFF poll interval. The
    /// underlying ledger request holds one state lock, so all fields reflect
    /// the same applied sequence.
    pub async fn user_state(
        &self,
        user: u64,
        asset: u32,
    ) -> Result<matchengine_perp_ledger::types::UserStateView, ApiError> {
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
            .user_state(user, asset, self.instrument, 256, 256)
            .await
            .map_err(perp_client_error)?;
        let mut cache = self.user_state_cache.lock().await;
        cache.retain(|_, (fetched_at, _)| now.duration_since(*fetched_at) < USER_STATE_CACHE_TTL);
        if cache.len() >= USER_STATE_CACHE_MAX_USERS {
            cache.clear();
        }
        cache.insert(user, (now, view.clone()));
        Ok(view)
    }

    /// Uncached state read for event-driven account updates. The normal poll
    /// cache can be up to one second old, which is too stale right after a
    /// fill event.
    pub async fn user_state_now(
        &self,
        user: u64,
        asset: u32,
    ) -> Result<matchengine_perp_ledger::types::UserStateView, ApiError> {
        let client = self.clients.for_user(user)?.clone();
        let instrument = self.instrument;
        crate::poll::coalesce_user_state(
            &self.user_state_flights,
            (user, asset),
            client.last_seq(),
            move || async move {
                client
                    .user_state(user, asset, instrument, 256, 256)
                    .await
                    .map_err(perp_client_error)
            },
        )
        .await
    }

    pub async fn clear_user_state_cache(&self) {
        self.user_state_cache.lock().await.clear();
    }

    pub async fn account(&self, user: u64, asset: u32) -> Result<AccountView, ApiError> {
        Ok(self.user_state(user, asset).await?.account)
    }

    pub async fn instrument(&self) -> Result<Option<InstrumentSpec>, ApiError> {
        let mut cache = self.instrument_cache.lock().await;
        if let Some((fetched_at, spec)) = cache.as_ref()
            && fetched_at.elapsed() < INSTRUMENT_CACHE_TTL
        {
            return Ok(Some(spec.clone()));
        }
        let spec = self
            .clients
            .primary()
            .instrument(self.instrument)
            .await
            .map_err(perp_client_error)?;
        match spec {
            Some(spec) => {
                *cache = Some((Instant::now(), spec.clone()));
                Ok(Some(spec))
            }
            None => {
                *cache = None;
                Ok(None)
            }
        }
    }

    /// Latest off-ledger mark observation, when a mark service is configured.
    pub async fn mark_view(&self) -> Result<Option<MarkView>, ApiError> {
        let Some(mark) = self.mark.as_ref() else {
            return Ok(None);
        };
        mark.view(self.instrument).await
    }

    /// Replicated perp risk view (mark checkpoint, funding, OI, insurance).
    pub async fn instrument_risk(&self) -> Result<Option<InstrumentRiskView>, ApiError> {
        self.clients
            .primary()
            .instrument_risk(self.instrument)
            .await
            .map_err(perp_client_error)
    }

    /// Newest-first retained order history for one user.
    pub async fn orders_for_user(
        &self,
        user: u64,
        before_seq: u64,
        limit: usize,
    ) -> Result<Vec<OrderView>, ApiError> {
        self.clients
            .for_user(user)?
            .orders_for_user(user, before_seq, limit)
            .await
            .map_err(perp_client_error)
    }

    /// Replicated collateral bridge transfers for one user (newest first).
    pub async fn bridge_transfers_for_user(
        &self,
        user: u64,
        limit: usize,
    ) -> Result<Vec<matchengine_perp_ledger::types::BridgeTransfer>, ApiError> {
        let value = self
            .clients
            .for_user(user)?
            .read_json(&format!("bridges:user:{user}:{}", limit.clamp(1, 4096)))
            .await
            .map_err(perp_client_error)?;
        let views: Vec<matchengine_perp_ledger::types::BridgeTransferView> =
            serde_json::from_value(value)
                .map_err(|error| ApiError::decode(format!("perp bridge transfers: {error}")))?;
        views
            .into_iter()
            .map(matchengine_perp_ledger::types::BridgeTransferView::into_transfer)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ApiError::decode(format!("perp bridge transfer: {error}")))
    }

    pub async fn positions(&self, user: u64) -> Result<Vec<PositionView>, ApiError> {
        // The caller normally reads through `perp_view`; this fallback keeps
        // the direct endpoint on the same cache.
        let asset = self
            .instrument()
            .await?
            .ok_or_else(|| ApiError::bad_request("perp instrument is not configured"))?
            .quote_asset;
        Ok(self.user_state(user, asset).await?.positions)
    }

    /// Create a durable spot<->perp collateral transfer. The bridge worker
    /// consumes it asynchronously; the BFF only creates the replicated record.
    pub async fn begin_transfer(
        &self,
        transfer_id: u128,
        user: u64,
        amount: Fixed,
        direction: BridgeDirection,
    ) -> Result<BridgeTransfer, ApiError> {
        if amount <= Fixed::ZERO {
            return Err(ApiError::bad_request(
                "bridge transfer amount must be positive",
            ));
        }
        let spec = self
            .instrument()
            .await?
            .ok_or_else(|| ApiError::bad_request("perp instrument is not configured"))?;
        let client = self.clients.for_user(user)?;
        let response = client
            .begin_bridge_transfer(
                transfer_id,
                user,
                spec.quote_asset,
                amount,
                direction,
                now_ms(),
            )
            .await
            .map_err(perp_client_error)?;
        match response.outcome {
            PerpOutcome::BridgeTransfer { .. } => client
                .bridge_transfer(transfer_id)
                .await
                .map_err(perp_client_error)?
                .ok_or_else(|| ApiError::decode("bridge transfer disappeared after creation")),
            PerpOutcome::Rejected { code } => Err(perp_error(code)),
            other => Err(ApiError::decode(format!(
                "unexpected perp BeginBridgeTransfer response: {other:?}"
            ))),
        }
    }

    /// One bridge transfer by id, used by the unified wallet to wait for the
    /// source -> spot leg before creating the destination leg.
    pub async fn transfer(
        &self,
        transfer_id: u128,
    ) -> Result<Option<matchengine_perp_ledger::types::BridgeTransfer>, ApiError> {
        for route in self.clients.routes() {
            if let Some(transfer) = route
                .client
                .bridge_transfer(transfer_id)
                .await
                .map_err(perp_client_error)?
            {
                return Ok(Some(transfer));
            }
        }
        Ok(None)
    }

    /// Recent transfers for one user, newest first.
    pub async fn transfers(
        &self,
        user: u64,
        limit: usize,
    ) -> Result<Vec<matchengine_perp_ledger::types::BridgeTransferView>, ApiError> {
        let asset = self
            .instrument()
            .await?
            .ok_or_else(|| ApiError::bad_request("perp instrument is not configured"))?
            .quote_asset;
        let mut rows = self.user_state(user, asset).await?.transfers;
        rows.truncate(limit.clamp(1, 256));
        Ok(rows)
    }

    /// Submit a batch of per-command ledger writes grouped by user shard.
    /// Returns per-item outcomes in input order; transport errors fail the
    /// call, while a replicated `Rejected` outcome stays item-local.
    async fn submit_order_command_batch(
        &self,
        items: Vec<(usize, usize, PerpCommand)>,
        expected: usize,
    ) -> Result<Vec<Result<(), ApiError>>, ApiError> {
        let mut groups: std::collections::BTreeMap<usize, Vec<(usize, PerpCommand)>> =
            std::collections::BTreeMap::new();
        for (position, index, command) in items {
            groups.entry(index).or_default().push((position, command));
        }
        let mut results: Vec<Option<Result<(), ApiError>>> = (0..expected).map(|_| None).collect();
        for (index, group) in groups {
            let commands: Vec<PerpCommand> =
                group.iter().map(|(_, command)| command.clone()).collect();
            let responses = self
                .clients
                .client_at(index)
                .submit_batch(&commands)
                .await
                .map_err(perp_client_error)?;
            if responses.len() != group.len() {
                return Err(ApiError::decode(format!(
                    "perp ledger batch returned {} responses for {} commands",
                    responses.len(),
                    group.len()
                )));
            }
            for ((position, _), response) in group.into_iter().zip(responses) {
                let item = match response.outcome {
                    PerpOutcome::Rejected { code } => Err(perp_error(code)),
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

    /// Release a set of reserved perp intents in one ledger `SubmitBatch`
    /// entry per user shard (batch failure rollback).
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
                PerpCommand::RejectPerpOrder {
                    order_id: *order_id,
                },
            ));
        }
        self.submit_order_command_batch(items, order_ids.len())
            .await
    }

    /// Bind every resting engine sequence in one ledger Raft entry per shard.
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
                PerpCommand::BindPerpOrder {
                    order_id,
                    engine_id: self.engine_id,
                    engine_sequence,
                    cell: 0,
                },
            ));
        }
        self.submit_order_command_batch(items, binds.len()).await
    }

    /// Request cancels for several intents in one ledger `SubmitBatch`.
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
                PerpCommand::CancelPerpIntent {
                    order_id: *order_id,
                },
            ));
        }
        self.submit_order_command_batch(items, order_ids.len())
            .await
    }

    /// Close dispatch outbox records after terminal engine events in one
    /// ledger `SubmitBatch`.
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
                PerpCommand::CancelPerpOrder {
                    order_id: *order_id,
                },
            ));
        }
        self.submit_order_command_batch(items, order_ids.len())
            .await
    }

    /// Bounded wait for several perp intents using one ledger `WaitOrders`
    /// RPC per shard (falling back to coalesced `GetOrders` polling against an
    /// older ledger).
    pub async fn wait_for_submits(
        &self,
        waits: &[(u128, Duration)],
    ) -> Vec<Result<Option<OrderView>, ApiError>> {
        let mut results: Vec<Option<Result<Option<OrderView>, ApiError>>> =
            (0..waits.len()).map(|_| None).collect();
        let mut groups: PerpSubmitWaitGroups = std::collections::BTreeMap::new();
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
            let specs: Vec<WaitOrder> = items
                .iter()
                .map(|(_, order_id, deadline, _)| WaitOrder {
                    order_id: *order_id,
                    kind: OutboxKind::Submit,
                    wait_ms: crate::poll::wait_millis(deadline.saturating_duration_since(now)),
                })
                .collect();
            match self.clients.client_at(index).wait_orders(&specs).await {
                Ok(views) if views.len() == items.len() => {
                    for ((position, _, _, _), view) in items.into_iter().zip(views) {
                        results[position] = Some(Ok(view));
                    }
                }
                Ok(views) => {
                    let error = ApiError::decode(format!(
                        "perp ledger WaitOrders returned {} views for {} ids",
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
                Err(PerpClientError::Status(status))
                    if status.code() == tonic::Code::Unimplemented =>
                {
                    self.wait_for_submits_polling(index, items, &mut results)
                        .await;
                }
                Err(error) => {
                    let error = perp_client_error(error);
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
        mut items: Vec<PerpSubmitWaitItem>,
        results: &mut [Option<Result<Option<OrderView>, ApiError>>],
    ) {
        let mut attempt = 0usize;
        loop {
            let ids: Vec<u128> = items.iter().map(|(_, id, _, _)| *id).collect();
            let views = match self.clients.client_at(index).orders(&ids).await {
                Ok(views) if views.len() == ids.len() => views,
                Ok(views) => {
                    let error = ApiError::decode(format!(
                        "perp ledger GetOrders returned {} views for {} ids",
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
                    let error = perp_client_error(error);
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
                if view.is_some() {
                    last = view;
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
        response: Result<PerpResponse, PerpClientError>,
        _command: &str,
    ) -> Result<(), ApiError> {
        match response.map_err(perp_client_error)?.outcome {
            PerpOutcome::Rejected { code } => Err(perp_error(code)),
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

fn perp_client_error(error: PerpClientError) -> ApiError {
    if let PerpClientError::Status(status) = &error
        && status.code() == tonic::Code::ResourceExhausted
    {
        let retry_ms = status
            .metadata()
            .get("retry-after-ms")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("10");
        return ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "perp_read_budget",
            format!("{} (retry after {retry_ms} ms)", status.message()),
        );
    }
    ApiError::new(
        StatusCode::BAD_GATEWAY,
        "perp_ledger_error",
        error.to_string(),
    )
}

fn perp_error(code: PerpErrorCode) -> ApiError {
    match code {
        PerpErrorCode::InsufficientCollateral => ApiError::new(
            StatusCode::BAD_REQUEST,
            "insufficient_collateral",
            "insufficient perp collateral for the requested margin",
        ),
        PerpErrorCode::UnknownOrder | PerpErrorCode::UnknownSequence => ApiError::new(
            StatusCode::NOT_FOUND,
            "perp_order_not_found",
            "perp order or engine sequence is not known to the ledger",
        ),
        PerpErrorCode::DuplicateClientKey | PerpErrorCode::TransferConflict => ApiError::conflict(
            "perp_conflict",
            "perp ledger reported a conflicting idempotency key",
        ),
        PerpErrorCode::StaleMark => ApiError::conflict(
            "stale_mark",
            "the perp mark checkpoint is stale; retry after a fresh checkpoint",
        ),
        PerpErrorCode::UnknownInstrument => ApiError::new(
            StatusCode::BAD_REQUEST,
            "unknown_instrument",
            "the perp instrument is not configured on the ledger",
        ),
        PerpErrorCode::BridgeNotBacked => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "bridge_not_backed",
            "perp collateral backing is not reconciled; new risk is paused",
        ),
        other => ApiError::bad_request(other.as_str()),
    }
}

fn perp_side(side: OrderSide) -> matchengine_perp_ledger::types::OrderSide {
    match side {
        OrderSide::Buy => matchengine_perp_ledger::types::OrderSide::Buy,
        OrderSide::Sell => matchengine_perp_ledger::types::OrderSide::Sell,
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::Arc as StdArc;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering as AtomicOrdering;

    use matchengine_perp_ledger::types::FundingNotional;
    use matchengine_perp_ledger::types::InstrumentSpec;
    use matchengine_perp_ledger::types::MarginTier;

    use super::*;

    fn spec() -> InstrumentSpec {
        InstrumentSpec {
            instrument_id: 1,
            target: 1,
            symbol_id: 1,
            base_asset: 2,
            quote_asset: 4,
            settlement_asset: 4,
            price_tick: Fixed::from_units(1),
            qty_step: Fixed::from_units(1),
            max_leverage: 20,
            margin_tiers: vec![MarginTier {
                max_notional: Fixed::from_units(1_000_000),
                max_leverage: 20,
                maintenance_margin_rate: Fixed::from_units(1) / Fixed::from_units(100),
            }],
            funding_interval_ms: 8 * 60 * 60 * 1000,
            funding_notional: FundingNotional::Mark,
            funding_rate_cap: Fixed::from_units(1) / Fixed::from_units(100),
            interest_rate: Fixed::ZERO,
            liquidation_fee_rate: Fixed::ZERO,
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            max_position: Fixed::from_units(1_000),
            max_order: Fixed::from_units(1_000),
            price_band_bps: 500,
            insurance_pool: 1,
            max_mark_age_ms: 5_000,
            max_mark_deviation_bps: 500,
        }
    }

    fn order(price: Fixed) -> Order {
        let mut order = Order::new(OrderSide::Buy, price, Fixed::from_units(1), 0);
        order.symbol_id = 1;
        order
    }

    fn mark_body(healthy: bool, mark: &str, timestamp_ms: u64, reason: &str) -> String {
        serde_json::json!({
            "instrument": 1,
            "epoch": 1,
            "mark": mark,
            "index": mark,
            "price1": mark,
            "price2": mark,
            "price3": mark,
            "basisEma": "0",
            "fundingRate": "0",
            "timestampMs": timestamp_ms,
            "healthy": healthy,
            "reason": reason,
            "sources": ["binance", "okx", "bybit"],
        })
        .to_string()
    }

    /// Minimal HTTP/1.1 mark service. `connection: close` makes every guard
    /// read a fresh request, so a test can change the body between calls by
    /// using separate servers.
    fn spawn_mark_service(status: &'static str, body: String) -> (String, StdArc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = StdArc::new(AtomicUsize::new(0));
        let hits_task = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut request = [0u8; 2048];
                let _ = stream.read(&mut request);
                hits_task.fetch_add(1, AtomicOrdering::SeqCst);
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (format!("http://{addr}"), hits)
    }

    fn enforcement(mark_addr: Option<&str>) -> PerpEnforcement {
        // The lazy perp client is never used by `guard_order`.
        PerpEnforcement::new("127.0.0.1:1", mark_addr, 1, 1, 1).unwrap()
    }

    fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    }

    #[tokio::test]
    async fn healthy_in_band_order_passes_and_reads_the_mark() {
        let (addr, hits) = spawn_mark_service("200 OK", mark_body(true, "100", now(), ""));
        let perp = enforcement(Some(&addr));
        perp.guard_order(&spec(), &order(Fixed::from_units(104)), false)
            .await
            .unwrap();
        assert_eq!(hits.load(AtomicOrdering::SeqCst), 1);
        // A second guard inside the cache window reuses the healthy mark.
        perp.guard_order(&spec(), &order(Fixed::from_units(104)), false)
            .await
            .unwrap();
        assert_eq!(hits.load(AtomicOrdering::SeqCst), 1);
        tokio::time::sleep(MARK_CACHE_TTL + Duration::from_millis(10)).await;
        perp.guard_order(&spec(), &order(Fixed::from_units(104)), false)
            .await
            .unwrap();
        assert_eq!(hits.load(AtomicOrdering::SeqCst), 2);
    }

    #[tokio::test]
    async fn out_of_band_limit_price_is_rejected_before_the_ledger() {
        let (addr, _) = spawn_mark_service("200 OK", mark_body(true, "100", now(), ""));
        let perp = enforcement(Some(&addr));
        let error = perp
            .guard_order(&spec(), &order(Fixed::from_units(106)), false)
            .await
            .unwrap_err();
        assert_eq!(error.status, StatusCode::BAD_REQUEST);
        assert_eq!(error.kind, "perp_price_band");
        assert!(error.message.contains("600 bps"), "{error}");
    }

    #[tokio::test]
    async fn stale_mark_halts_new_risk_but_not_a_reduce() {
        let (addr, _) = spawn_mark_service("200 OK", mark_body(true, "100", now() - 60_000, ""));
        let perp = enforcement(Some(&addr));
        let error = perp
            .guard_order(&spec(), &order(Fixed::from_units(100)), false)
            .await
            .unwrap_err();
        assert_eq!(error.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.kind, "perp_mark_stale");
        perp.guard_order(&spec(), &order(Fixed::ZERO), true)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn unhealthy_mark_halts_new_risk_with_the_reason() {
        let (addr, _) = spawn_mark_service(
            "200 OK",
            mark_body(false, "100", now(), "mark/index deviation"),
        );
        let perp = enforcement(Some(&addr));
        let error = perp
            .guard_order(&spec(), &order(Fixed::from_units(100)), false)
            .await
            .unwrap_err();
        assert_eq!(error.kind, "perp_mark_unhealthy");
        assert!(error.message.contains("mark/index deviation"), "{error}");
    }

    #[tokio::test]
    async fn mark_service_errors_and_missing_marks_fail_closed() {
        let (addr, _) = spawn_mark_service("503 Service Unavailable", "{}".to_string());
        let perp = enforcement(Some(&addr));
        let error = perp
            .guard_order(&spec(), &order(Fixed::from_units(100)), false)
            .await
            .unwrap_err();
        assert_eq!(error.kind, "perp_mark_unavailable");
    }

    #[tokio::test]
    async fn an_unconfigured_mark_service_keeps_the_demo_path() {
        let perp = enforcement(None);
        perp.guard_order(&spec(), &order(Fixed::from_units(100)), false)
            .await
            .unwrap();
    }

    fn intent(
        price: Fixed,
        volume: Fixed,
        filled_volume: Fixed,
        leverage: u32,
        hold_amount: Fixed,
        maker_fee_rate: Fixed,
        taker_fee_rate: Fixed,
    ) -> OrderIntent {
        let mut engine_order = Order::new(OrderSide::Buy, price, volume, 0);
        engine_order.symbol_id = 1;
        engine_order.maker_fee_rate = maker_fee_rate;
        engine_order.taker_fee_rate = taker_fee_rate;
        OrderIntent {
            id: 1,
            client_key: 1,
            user: 7,
            instrument: 1,
            side: matchengine_perp_ledger::types::OrderSide::Buy,
            price,
            volume,
            filled_volume,
            reduce_only: false,
            leverage,
            hold_id: 1,
            hold_asset: 4,
            hold_amount,
            state: OrderState::PartiallyFilled,
            cancel_pending: false,
            pending_amend: None,
            engine_id: Some(1),
            engine_sequence: Some(1),
            cell: 0,
            decision_id: None,
            engine_order,
            created_seq: 1,
            updated_seq: 2,
        }
    }

    #[test]
    fn partial_fill_amend_uses_remaining_hold_and_does_not_inflate_collateral() {
        let spec = spec();
        let price = Fixed::from_units(100);
        let leverage = 10;
        // 10 @ 100 held 100 margin + 1 fee. Four contracts filled at the
        // order price consumed 40 margin + 0.4 fee, leaving 60.6 on the hold.
        let order = intent(
            price,
            Fixed::from_units(10),
            Fixed::from_units(4),
            leverage,
            Fixed::from_units(101),
            Fixed::from_units(1) / Fixed::from_units(1_000),
            Fixed::from_units(1) / Fixed::from_units(1_000),
        );
        assert_eq!(order.open_volume(), Fixed::from_units(6));
        let new_open = Fixed::from_units(8);
        let hold = amended_hold_amount(
            &spec,
            &order,
            price,
            new_open,
            Some(Fixed::from_units(606) / Fixed::from_units(10)),
        )
        .unwrap();
        // 8 @ 100 requires 80 margin; preserving the 1% fee ratio gives 80.8,
        // not the 134.67 produced by scaling the stale original hold by the
        // smaller remaining open volume.
        assert_eq!(hold, Fixed::from_units(808) / Fixed::from_units(10));

        // Once that amend is confirmed, another partial fill followed by a
        // reduction amend keeps the same ratio without compounding.
        let mut after = order;
        after.volume = Fixed::from_units(12);
        after.filled_volume = Fixed::from_units(6);
        after.hold_amount = hold;
        let reduced = amended_hold_amount(
            &spec,
            &after,
            price,
            Fixed::from_units(6),
            Some(Fixed::from_units(606) / Fixed::from_units(10)),
        )
        .unwrap();
        assert_eq!(reduced, Fixed::from_units(606) / Fixed::from_units(10));
    }

    #[test]
    fn small_amend_holds_stay_sub_unit() {
        let spec = spec();
        let price = Fixed::from_units(100);
        let order = intent(
            price,
            Fixed::from_units(1) / Fixed::from_units(10_000),
            Fixed::ZERO,
            10,
            Fixed::from_units(1) / Fixed::from_units(10_000),
            Fixed::from_units(1) / Fixed::from_units(1_000),
            Fixed::from_units(1) / Fixed::from_units(1_000),
        );
        let hold = amended_hold_amount(
            &spec,
            &order,
            price,
            Fixed::from_units(2) / Fixed::from_units(10_000),
            None,
        )
        .unwrap();
        // 2e-4 @ 100 = 0.02 notional -> 0.002 margin + 0.00002 fee.
        assert!(
            hold < Fixed::from_units(1),
            "unexpected inflated hold: {hold}"
        );
        assert_eq!(hold, Fixed::from_units(202) / Fixed::from_units(100_000));
    }

    #[test]
    fn amend_hold_falls_back_to_fee_inclusive_terms_without_hold_read() {
        let spec = spec();
        let price = Fixed::from_units(100);
        let order = intent(
            price,
            Fixed::from_units(10),
            Fixed::from_units(4),
            10,
            Fixed::from_units(101),
            Fixed::from_units(1) / Fixed::from_units(1_000),
            Fixed::from_units(1) / Fixed::from_units(1_000),
        );
        let hold = amended_hold_amount(&spec, &order, price, Fixed::from_units(8), None).unwrap();
        // New margin 80 + 0.8 fee, never the inflated stale-hold ratio.
        assert_eq!(hold, Fixed::from_units(808) / Fixed::from_units(10));
    }

    #[test]
    fn below_step_volume_is_rejected_before_the_intent() {
        let mut spec = spec();
        spec.qty_step = Fixed::from_units(1) / Fixed::from_units(10_000);
        let mut order = order(Fixed::from_units(100));
        order.volume = Fixed::from_units(1) / Fixed::from_units(100_000);
        let error = validate_order_shape(&spec, &order).unwrap_err();
        assert_eq!(error.status, StatusCode::BAD_REQUEST);
        assert!(error.message.contains("0.0001"), "{error}");
        assert!(error.message.contains("minimum quantity step"), "{error}");
    }

    #[test]
    fn a_volume_between_steps_is_rejected() {
        let mut spec = spec();
        spec.qty_step = Fixed::from_units(1) / Fixed::from_units(10_000);
        let mut order = order(Fixed::from_units(100));
        order.volume = Fixed::from_units(15) / Fixed::from_units(100_000);
        let error = validate_order_shape(&spec, &order).unwrap_err();
        assert!(error.message.contains("multiple"), "{error}");
    }

    #[test]
    fn a_non_tick_price_is_rejected() {
        let mut spec = spec();
        spec.price_tick = Fixed::from_units(1) / Fixed::from_units(100);
        let order = order(Fixed::from_units(100_505) / Fixed::from_units(1_000));
        let error = validate_order_shape(&spec, &order).unwrap_err();
        assert!(error.message.contains("price tick"), "{error}");
    }

    #[test]
    fn valid_shape_crosses_the_guard() {
        let mut spec = spec();
        spec.price_tick = Fixed::from_units(1) / Fixed::from_units(100);
        spec.qty_step = Fixed::from_units(1) / Fixed::from_units(10_000);
        let mut order = order(Fixed::from_units(10_005) / Fixed::from_units(100));
        order.volume = Fixed::from_units(2) / Fixed::from_units(10_000);
        validate_order_shape(&spec, &order).unwrap();
    }

    #[test]
    fn exhausted_perp_read_budget_maps_to_429() {
        let mut status = tonic::Status::resource_exhausted(
            "perp ledger read budget exhausted: inflight reads 2/2",
        );
        status
            .metadata_mut()
            .insert("retry-after-ms", "1000".parse().unwrap());
        let error = perp_client_error(PerpClientError::Status(status));
        assert_eq!(error.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(error.kind, "perp_read_budget");
        assert!(error.message.contains("read budget"), "{error}");
        assert!(error.message.contains("retry after 1000 ms"), "{error}");
    }
}
