//! Options-ledger and pricer integration for the BFF.
//!
//! An options target keeps the same ledger-only contract as spot and perp: the
//! BFF writes a durable `PlaceOptionIntent` (premium for a buy, stress initial
//! margin for a sell) and returns the intent. `options-dispatcher` is the sole
//! engine writer; `options-ingestor` applies fills to the signed position.
//! Pricing, IV and stress values stay off-ledger in `options-pricer`; the BFF
//! only reads its chain/mark view for display and the Binance-compatible API.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use actix_web::http::StatusCode;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::risk::ChainPage;
use matchengine_options_ledger::types::BRIDGE_REF_NAMESPACE;
use matchengine_options_ledger::types::BridgeDirection;
use matchengine_options_ledger::types::BridgeState;
use matchengine_options_ledger::types::ContractStatus;
use matchengine_options_ledger::types::MarginMode;
use matchengine_options_ledger::types::OptionAccountRisk;
use matchengine_options_ledger::types::OptionCommand;
use matchengine_options_ledger::types::OptionContractSpec;
use matchengine_options_ledger::types::OptionErrorCode;
use matchengine_options_ledger::types::OptionMarginQuote;
use matchengine_options_ledger::types::OptionOutcome;
use matchengine_options_ledger::types::OptionPositionView;
use matchengine_options_ledger::types::OptionResponse;
use matchengine_options_ledger::types::OptionRight;
use matchengine_options_ledger::types::OptionRiskCheckpoint;
use matchengine_options_ledger::types::OrderSide as OptionSide;
use matchengine_options_ledger::types::OrderState;
use matchengine_options_ledger::types::OrderView;
use matchengine_options_ledger::types::OutboxState;
use matchengine_options_ledger::types::UserOverviewView;
use matchengine_options_ledger::types::UserStateView;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::order_book::OrderType;
use matchengine_raft::order_book::TimeInForce;
use matchengine_raft::order_book::VolumeUnit;
use serde::Deserialize;
use serde::Serialize;

use crate::state::ApiError;

const CONTRACT_CACHE_TTL: Duration = Duration::from_secs(1);
/// Entry-path contract cache window. A cached record is used for placement
/// only while it is non-trading-safe; non-trading cached statuses are refreshed
/// immediately so a reopened contract is not rejected from stale state. The
/// ledger repeats contract/status/terms gates authoritatively on reserve.
const ENTRY_CONTRACT_CACHE_TTL: Duration = Duration::from_millis(250);
/// Entry-path target close-only cache window for an open cached gate. A closed
/// cached gate is always re-probed; the ledger's target gate remains
/// authoritative if a target closes inside the open window.
const ENTRY_TARGET_STATUS_CACHE_TTL: Duration = Duration::from_millis(250);
/// Bound the catalog/backends contract snapshot so a slow or unreachable
/// options ledger never stalls `/api/v1/backends` or exchangeInfo (#64b).
pub(crate) const CATALOG_CONTRACT_READ_TIMEOUT: Duration = Duration::from_millis(100);
/// One pricer publication is 1 s; coalesce concurrent mark reads for less than
/// one publication so a burst of fallback/BFF clients does not fan out.
const PRICER_MARK_TTL: Duration = Duration::from_millis(750);
/// Collision-resistant but Binance `orderId`-sized (i64 range).
const ORDER_ID_MASK: u128 = (1 << 62) - 1;

/// One durable options intent returned to the API layer.
#[derive(Debug, Clone, Copy)]
pub struct OptionsIntent {
    pub order_id: u128,
    pub state: OrderState,
    pub available: Fixed,
    pub held: Fixed,
}

/// One per-order outcome from a scoped options mass-cancel.
#[derive(Debug, Clone)]
pub struct OptionsCancelOutcome {
    pub order_id: u128,
    pub client_order_id: Option<String>,
    pub engine_sequence: Option<u64>,
    pub state: OrderState,
    pub cancel_pending: bool,
    /// Binance-style numeric code: `0` for accepted requests.
    pub code: i64,
    pub msg: String,
}

/// Result of a scoped options mass-cancel. `cancelled` records accepted cancel
/// requests/terminal orders, `pending` records orders that were already
/// cancel-pending, and `errors` records per-order ledger rejections.
#[derive(Debug, Clone, Default)]
pub struct OptionsCancelReport {
    pub cancelled: Vec<OptionsCancelOutcome>,
    pub pending: Vec<OptionsCancelOutcome>,
    pub errors: Vec<OptionsCancelOutcome>,
}

impl OptionsCancelReport {
    pub fn merge(&mut self, other: OptionsCancelReport) {
        self.cancelled.extend(other.cancelled);
        self.pending.extend(other.pending);
        self.errors.extend(other.errors);
    }
}

/// Map a replicated options rejection to a stable numeric API code.
pub fn option_error_numeric(code: OptionErrorCode) -> i64 {
    match code {
        OptionErrorCode::UnknownOrder => -2013,
        OptionErrorCode::UnknownContract
        | OptionErrorCode::UnknownTarget
        | OptionErrorCode::UnknownSequence
        | OptionErrorCode::UnknownBridgeTransfer
        | OptionErrorCode::UnknownInsurancePool
        | OptionErrorCode::UnknownPosition => -1121,
        OptionErrorCode::InsufficientCollateral => -2018,
        OptionErrorCode::InvalidContract
        | OptionErrorCode::ContractExists
        | OptionErrorCode::InvalidOrder
        | OptionErrorCode::InvalidBatch
        | OptionErrorCode::InvalidSettlementPrice
        | OptionErrorCode::InvalidBridgeTransfer
        | OptionErrorCode::InvalidBridgeTransition
        | OptionErrorCode::InvalidRiskPolicy
        | OptionErrorCode::InvalidRiskCheckpoint => -1013,
        OptionErrorCode::ContractNotTrading
        | OptionErrorCode::ContractClosed
        | OptionErrorCode::TargetClosed
        | OptionErrorCode::AccountCloseOnly
        | OptionErrorCode::PositionLimit
        | OptionErrorCode::QuoteExceeded
        | OptionErrorCode::LeverageAboveCap
        | OptionErrorCode::MarginTopUpRequired
        | OptionErrorCode::StaleRisk
        | OptionErrorCode::RiskCheckpointMissing
        | OptionErrorCode::BridgeNotBacked
        | OptionErrorCode::AmendPending
        | OptionErrorCode::NoPendingAmend
        | OptionErrorCode::DuplicateClientKey
        | OptionErrorCode::TransferConflict
        | OptionErrorCode::DecisionConflict
        | OptionErrorCode::ContractNotExpired
        | OptionErrorCode::ExpiryAlreadySettled
        | OptionErrorCode::OpenOrdersRemain
        | OptionErrorCode::AccountHealthy => -2010,
    }
}

/// Ledger + pricer handles for one options target.
pub struct OptionsEnforcement {
    client: OptionLedgerClient,
    ledger_addr: String,
    pricer: Option<PricerClient>,
    target: u64,
    contract_id: u32,
    /// LiveContract phase from the reloadable target file. Empty means
    /// unprojected; the ledger remains authoritative in that case.
    phase: String,
    next_id: AtomicU64,
    contract_cache: tokio::sync::Mutex<Option<(Instant, OptionContractSpec)>>,
    /// Fresh contract reads coalesced by arrival time (no stale reuse after a
    /// completed read).
    contract_fresh_last: tokio::sync::Mutex<Option<(Instant, OptionContractSpec)>>,
    /// Short-lived entry-path target close-only cache for an open gate.
    target_status_cache: tokio::sync::Mutex<Option<(Instant, Option<bool>)>>,
    /// Fresh target-status reads coalesced by arrival time.
    target_status_last: tokio::sync::Mutex<Option<(Instant, Option<bool>)>>,
    /// Latest replicated contract status observed for `contract_id`. `info()`
    /// is synchronous, so it reads this cache to keep `/api/v1/backends` and
    /// the other catalog surfaces aligned with the ledger contract status
    /// (#64b).
    cached_status: std::sync::Mutex<Option<ContractStatus>>,
}

/// One options placement command prepared for a shared ledger
/// `SubmitBatch`. `ledger_addr` groups contracts that live on the same
/// replicated ledger even when the batch crosses several contract targets.
pub struct OptionsBatchPlaceCommand {
    pub ledger_addr: String,
    pub client: OptionLedgerClient,
    pub command: OptionCommand,
}

/// Reserve every prepared placement in one ledger `SubmitBatch` per ledger,
/// preserving request order in the per-item outcomes. A transport or decode
/// failure marks the affected ledger group's items as errors while other
/// ledgers in the same caller batch keep their results.
pub async fn submit_place_batch(
    commands: Vec<OptionsBatchPlaceCommand>,
) -> Vec<Result<OptionsIntent, ApiError>> {
    let expected = commands.len();
    let mut slots: Vec<Option<Result<OptionsIntent, ApiError>>> =
        (0..expected).map(|_| None).collect();
    let mut groups: std::collections::BTreeMap<
        String,
        (OptionLedgerClient, Vec<(usize, OptionCommand)>),
    > = std::collections::BTreeMap::new();
    for (index, item) in commands.into_iter().enumerate() {
        let entry = groups
            .entry(item.ledger_addr)
            .or_insert_with(|| (item.client.clone(), Vec::new()));
        entry.1.push((index, item.command));
    }
    for (_, (client, group)) in groups {
        let (positions, commands): (Vec<usize>, Vec<OptionCommand>) = group.into_iter().unzip();
        let count = commands.len();
        match client.submit_batch(&commands).await {
            Ok(responses) if responses.len() == count => {
                for (position, response) in positions.into_iter().zip(responses) {
                    slots[position] = Some(OptionsEnforcement::intent_from_response(response));
                }
            }
            Ok(responses) => {
                let message = format!(
                    "options ledger batch returned {} responses for {} commands",
                    responses.len(),
                    count
                );
                for position in positions {
                    slots[position] = Some(Err(ApiError::decode(message.clone())));
                }
            }
            Err(error) => {
                let error = ledger_error(error);
                let message = error.message;
                for position in positions {
                    slots[position] = Some(Err(ApiError::new(
                        error.status,
                        error.kind,
                        message.clone(),
                    )));
                }
            }
        }
    }
    slots
        .into_iter()
        .map(|slot| slot.unwrap_or_else(|| Err(ApiError::decode("missing batch response"))))
        .collect()
}

impl OptionsEnforcement {
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        addr: &str,
        pricer_addr: Option<&str>,
        target: u64,
        contract: u32,
        phase: String,
    ) -> Result<Self, ApiError> {
        let client = OptionLedgerClient::connect_lazy_uri(addr)
            .map_err(|error| ApiError::decode(format!("options ledger client: {error}")))?;
        Self::new_with_client(addr, client, pricer_addr, target, contract, phase)
    }

    /// Builds an options target around a client shared with the other
    /// contracts on the same options ledger. One shared gRPC channel replaces
    /// one channel per contract on a 146-contract chain.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_client(
        addr: &str,
        client: OptionLedgerClient,
        pricer_addr: Option<&str>,
        target: u64,
        contract: u32,
        phase: String,
    ) -> Result<Self, ApiError> {
        if contract == 0 {
            return Err(ApiError::not_configured(
                "an options target needs a positive optionsContract id",
            ));
        }
        let pricer = pricer_addr.map(PricerClient::new).transpose()?;
        Ok(Self {
            client,
            ledger_addr: addr.to_string(),
            pricer,
            target,
            contract_id: contract,
            phase,
            next_id: AtomicU64::new(1),
            contract_cache: tokio::sync::Mutex::new(None),
            contract_fresh_last: tokio::sync::Mutex::new(None),
            target_status_cache: tokio::sync::Mutex::new(None),
            target_status_last: tokio::sync::Mutex::new(None),
            cached_status: std::sync::Mutex::new(None),
        })
    }

    pub fn target(&self) -> u64 {
        self.target
    }

    /// Replicated options target close-only gate for the BFF phase overlay
    /// (#63h). Concurrent callers arriving while a read is in flight share its
    /// result; a caller arriving after the read completed starts a new read so
    /// nothing stale is returned across sequential status changes.
    pub async fn target_close_only(&self) -> Result<Option<bool>, tonic::Code> {
        let arrived = Instant::now();
        let mut last = self.target_status_last.lock().await;
        if let Some((fetched_at, value)) = *last
            && fetched_at > arrived
        {
            return Ok(value);
        }
        let value = self.fetch_target_close_only().await?;
        *last = Some((Instant::now(), value));
        Ok(value)
    }

    async fn fetch_target_close_only(&self) -> Result<Option<bool>, tonic::Code> {
        match self.client.target_status(self.target).await {
            Ok(Some(status)) => Ok(Some(status.close_only)),
            Ok(None) => Ok(None),
            Err(matchengine_options_ledger::client::ClientError::Status(status)) => {
                Err(status.code())
            }
            Err(_) => Err(tonic::Code::Unavailable),
        }
    }

    /// Entry-path target gate: reuse an open cached answer for a short window
    /// and always re-probe a closed gate so reopen is immediate.
    async fn target_close_only_for_entry(&self) -> Result<Option<bool>, tonic::Code> {
        let mut cache = self.target_status_cache.lock().await;
        if let Some((fetched_at, value)) = *cache
            && fetched_at.elapsed() < ENTRY_TARGET_STATUS_CACHE_TTL
            && value != Some(true)
        {
            return Ok(value);
        }
        let value = self.fetch_target_close_only().await?;
        *cache = Some((Instant::now(), value));
        Ok(value)
    }

    pub fn contract_id(&self) -> u32 {
        self.contract_id
    }

    pub fn client(&self) -> &OptionLedgerClient {
        &self.client
    }

    pub fn ledger_addr(&self) -> &str {
        &self.ledger_addr
    }

    pub fn pricer(&self) -> Option<&PricerClient> {
        self.pricer.as_ref()
    }

    pub fn pricer_client(&self) -> Option<PricerClient> {
        self.pricer.clone()
    }

    pub fn cached_status(&self) -> Option<ContractStatus> {
        *self
            .cached_status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn remember_status(&self, status: ContractStatus) {
        *self
            .cached_status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(status);
    }

    /// Seeds the per-target metadata cache from a ledger-wide `contracts()`
    /// snapshot (used by `/api/v1/backends` and exchangeInfo so the catalog
    /// resolves status from one read per ledger instead of one per contract).
    pub async fn remember_contract(&self, spec: &OptionContractSpec) {
        if spec.contract_id == self.contract_id && spec.target == self.target {
            self.remember_status(spec.status);
            *self.contract_cache.lock().await = Some((Instant::now(), spec.clone()));
        }
    }

    fn target_accepts_new_risk(&self) -> bool {
        let phase = self.phase.trim().to_ascii_lowercase();
        // `feed_pending` is a market-data readiness phase, not a risk phase:
        // the ledger's close-only/last-trade gate remains authoritative, and
        // a missing feed must not silently turn the whole option chain
        // close-only. The ledger still rejects a short without a fresh mark.
        phase.is_empty()
            || matches!(
                phase.as_str(),
                "trading" | "listed" | "ready" | "feed_pending"
            )
    }

    /// All contracts configured on this ledger (one read) for chain metadata
    /// (#63h).
    pub async fn contracts(&self) -> Result<Vec<OptionContractSpec>, ApiError> {
        let specs = self.client.contracts().await.map_err(ledger_error)?;
        if let Some(spec) = specs
            .iter()
            .find(|spec| spec.contract_id == self.contract_id)
        {
            self.remember_status(spec.status);
        }
        Ok(specs)
    }

    pub async fn contract(&self) -> Result<OptionContractSpec, ApiError> {
        {
            let cache = self.contract_cache.lock().await;
            if let Some((fetched_at, spec)) = cache.as_ref()
                && fetched_at.elapsed() < CONTRACT_CACHE_TTL
            {
                return Ok(spec.clone());
            }
        }
        self.contract_fresh().await
    }

    /// Fresh contract read that bypasses the 1 s metadata cache and refreshes
    /// it; used by the contract read so status/terms changes are visible
    /// immediately (#63h). Concurrent callers arriving while a read is in
    /// flight share that result; a caller arriving after it completed starts a
    /// new read, so sequential status changes are never served stale.
    pub async fn contract_fresh(&self) -> Result<OptionContractSpec, ApiError> {
        let arrived = Instant::now();
        let mut last = self.contract_fresh_last.lock().await;
        if let Some((fetched_at, spec)) = last.as_ref()
            && *fetched_at > arrived
        {
            return Ok(spec.clone());
        }
        let spec = self
            .client
            .contract(self.contract_id)
            .await
            .map_err(ledger_error)?
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "options_contract_missing",
                    format!("option contract {} is not configured", self.contract_id),
                )
            })?;
        if spec.target != self.target {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "options_target_mismatch",
                format!(
                    "contract {} belongs to target {}, not configured target {}",
                    self.contract_id, spec.target, self.target
                ),
            ));
        }
        self.remember_status(spec.status);
        let now = Instant::now();
        *self.contract_cache.lock().await = Some((now, spec.clone()));
        *last = Some((now, spec.clone()));
        Ok(spec)
    }

    /// Contract read for an order-entry attempt. Trading terms are cached for
    /// a short window; non-trading cached states are refreshed immediately so a
    /// reopened contract is usable without waiting for TTL expiry. The ledger
    /// repeats the contract gates and computes the authoritative hold/terms.
    async fn contract_for_entry(&self, reduce_only: bool) -> Result<OptionContractSpec, ApiError> {
        {
            let cache = self.contract_cache.lock().await;
            if let Some((fetched_at, spec)) = cache.as_ref()
                && fetched_at.elapsed() < ENTRY_CONTRACT_CACHE_TTL
                && (spec.status.accepts_new_risk()
                    || (reduce_only && spec.status.accepts_reduction()))
            {
                return Ok(spec.clone());
            }
        }
        self.contract_fresh().await
    }

    /// Mirrors the ledger's entry gate before a quote or durable intent is
    /// created (#64b). The ledger remains authoritative; this rejects a
    /// pending/halted/settling contract (and a passed last-trade cutoff)
    /// before any intent or margin quote is produced.
    async fn ensure_contract_tradable(
        &self,
        spec: &OptionContractSpec,
        reduce_only: bool,
        now_ms: u64,
        cache_target: bool,
    ) -> Result<(), ApiError> {
        if !(spec.status.accepts_new_risk() || (reduce_only && spec.status.accepts_reduction())) {
            return Err(option_error(OptionErrorCode::ContractNotTrading));
        }
        // Defense in depth: the LiveContract projection may say close-only or
        // settling before the ledger contract cache catches up. The ledger's
        // own `accepts_new_risk` gate remains authoritative; this only blocks a
        // new non-reduce-only order earlier (#53d).
        if !reduce_only && !self.target_accepts_new_risk() {
            return Err(option_error(OptionErrorCode::ContractNotTrading));
        }
        if !reduce_only && now_ms >= spec.last_trade_ts {
            return Err(option_error(OptionErrorCode::ContractNotTrading));
        }
        // The replicated target close-only gate is overlaid onto the catalog
        // phase/tradingStatus (#63h). Check it here too so a quote or intent
        // cannot disagree with the advertised CLOSE_ONLY status while the
        // background phase cache is refreshing (#64b).
        if !reduce_only {
            let target = if cache_target {
                self.target_close_only_for_entry().await
            } else {
                self.target_close_only().await
            };
            match target {
                Ok(Some(true)) => {
                    return Err(option_error(OptionErrorCode::ContractNotTrading));
                }
                Ok(_) | Err(tonic::Code::Unimplemented) => {}
                Err(_) => return Err(option_error(OptionErrorCode::ContractNotTrading)),
            }
        }
        Ok(())
    }

    /// Validate the contract/terms and build one durable options placement
    /// command without submitting it. Callers can collect commands for
    /// several contracts on the same ledger and send one `submit_batch`.
    #[allow(clippy::too_many_arguments)]
    pub async fn build_place_intent_command(
        &self,
        user: u64,
        client_order_id: Option<&str>,
        side: OptionSide,
        price: Fixed,
        volume: Fixed,
        margin_mode: MarginMode,
        requested_leverage: u32,
        reduce_only: bool,
        expected_risk_epoch: u64,
        max_initial_margin: Fixed,
        tif: TimeInForce,
        post_only: bool,
    ) -> Result<(u128, OptionCommand), ApiError> {
        let spec = self.contract_for_entry(reduce_only).await?;
        let now = now_ms();
        self.ensure_contract_tradable(&spec, reduce_only, now, true)
            .await?;
        if price <= Fixed::ZERO || volume <= Fixed::ZERO {
            return Err(ApiError::bad_request(
                "option price and quantity must be positive",
            ));
        }
        let order_id = self.new_order_id(user, client_order_id);
        let client_key = client_order_id.map_or(order_id, |key| {
            matchengine_options_ledger::client::client_key(user, self.target, key)
        });
        let engine_side = match side {
            OptionSide::Buy => OrderSide::Buy,
            OptionSide::Sell => OrderSide::Sell,
        };
        let mut engine_order = Order::new(engine_side, price, volume, 0);
        engine_order.symbol_id = spec.symbol_id;
        engine_order.owner_id = Some(user);
        engine_order.live = OrderType::Limit;
        engine_order.tif = tif;
        engine_order.post_only = post_only;
        engine_order.volume_unit = VolumeUnit::Base;
        engine_order.maker_fee_rate = spec.maker_fee_rate;
        engine_order.taker_fee_rate = spec.taker_fee_rate;
        engine_order.timestamp = now;
        let command = if let Some(raw) = client_order_id.filter(|raw| !raw.is_empty()) {
            OptionCommand::PlaceOptionIntentWithClientOrderId {
                order_id,
                client_key,
                user,
                contract: self.contract_id,
                side,
                price,
                volume,
                margin_mode,
                requested_leverage,
                expected_risk_epoch,
                max_initial_margin,
                reduce_only,
                hold_id: order_id,
                now_ms: now,
                client_order_id: raw.to_string(),
                engine_order,
            }
        } else {
            OptionCommand::PlaceOptionIntent {
                order_id,
                client_key,
                user,
                contract: self.contract_id,
                side,
                price,
                volume,
                margin_mode,
                requested_leverage,
                expected_risk_epoch,
                max_initial_margin,
                reduce_only,
                hold_id: order_id,
                now_ms: now,
                engine_order,
            }
        };
        Ok((order_id, command))
    }

    pub fn intent_from_response(response: OptionResponse) -> Result<OptionsIntent, ApiError> {
        match response.outcome {
            OptionOutcome::Intent {
                order_id,
                state,
                available,
                held,
                ..
            } => Ok(OptionsIntent {
                order_id,
                state,
                available,
                held,
            }),
            OptionOutcome::Rejected { code } => Err(option_error(code)),
            other => Err(ApiError::decode(format!(
                "unexpected PlaceOptionIntent response: {other:?}"
            ))),
        }
    }

    /// Reserve premium/margin and create the durable intent. Idempotent by
    /// `(user, target, clientOrderId)`.
    #[allow(clippy::too_many_arguments)]
    pub async fn place_intent(
        &self,
        user: u64,
        client_order_id: Option<&str>,
        side: OptionSide,
        price: Fixed,
        volume: Fixed,
        margin_mode: MarginMode,
        requested_leverage: u32,
        reduce_only: bool,
        expected_risk_epoch: u64,
        max_initial_margin: Fixed,
        tif: TimeInForce,
        post_only: bool,
    ) -> Result<OptionsIntent, ApiError> {
        let (_, command) = self
            .build_place_intent_command(
                user,
                client_order_id,
                side,
                price,
                volume,
                margin_mode,
                requested_leverage,
                reduce_only,
                expected_risk_epoch,
                max_initial_margin,
                tif,
                post_only,
            )
            .await?;
        let response = self.client.submit(&command).await.map_err(ledger_error)?;
        Self::intent_from_response(response)
    }

    /// Create one durable collateral-bridge transfer. The standalone bridge
    /// worker owns the spot/option legs; the BFF only records the request.
    pub async fn begin_collateral_transfer(
        &self,
        user: u64,
        amount: Fixed,
        direction: BridgeDirection,
        client_ref: &str,
    ) -> Result<(u128, BridgeState, u32), ApiError> {
        if amount <= Fixed::ZERO {
            return Err(ApiError::bad_request(
                "collateral transfer amount must be positive",
            ));
        }
        let spec = self.contract().await?;
        let transfer_id = self.new_transfer_id(user, client_ref);
        let response = self
            .client
            .begin_bridge_transfer(
                transfer_id,
                user,
                spec.settlement_asset,
                amount,
                direction,
                now_ms(),
            )
            .await
            .map_err(ledger_error)?;
        match response.outcome {
            OptionOutcome::BridgeTransfer {
                transfer_id, state, ..
            } => Ok((transfer_id, state, spec.settlement_asset)),
            OptionOutcome::Rejected { code } => Err(option_error(code)),
            other => Err(ApiError::decode(format!(
                "unexpected BeginBridgeTransfer response: {other:?}"
            ))),
        }
    }

    fn new_transfer_id(&self, user: u64, client_ref: &str) -> u128 {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"matchengine-options-collateral-v1");
        hasher.update(&user.to_le_bytes());
        hasher.update(&self.target.to_le_bytes());
        hasher.update(client_ref.as_bytes());
        let digest = hasher.finalize();
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&digest.as_bytes()[..16]);
        (u128::from_le_bytes(bytes) & !BRIDGE_REF_NAMESPACE).max(1)
    }

    pub async fn risk_checkpoint(
        &self,
        underlying: u32,
    ) -> Result<Option<OptionRiskCheckpoint>, ApiError> {
        self.client
            .risk_checkpoint(underlying)
            .await
            .map_err(ledger_error)
    }

    pub async fn cancel_intent(&self, order_id: u128) -> Result<OrderView, ApiError> {
        let response = self
            .client
            .cancel_intent(order_id)
            .await
            .map_err(ledger_error)?;
        match response.outcome {
            OptionOutcome::Rejected { code } => Err(option_error(code)),
            _ => self
                .client
                .order(order_id)
                .await
                .map_err(ledger_error)?
                .ok_or_else(|| option_error(OptionErrorCode::UnknownOrder)),
        }
    }

    pub async fn order(&self, order_id: u128) -> Result<Option<OrderView>, ApiError> {
        self.client.order(order_id).await.map_err(ledger_error)
    }

    pub async fn find_by_client_key(
        &self,
        user: u64,
        client_order_id: &str,
    ) -> Result<Option<OrderView>, ApiError> {
        let key =
            matchengine_options_ledger::client::client_key(user, self.target, client_order_id);
        self.client
            .order_by_client_key(user, key)
            .await
            .map_err(ledger_error)
    }

    /// Scoped newest-first order page for one user across a contract set
    /// (#63d). `before` is the exclusive `created_seq` cursor.
    #[allow(clippy::too_many_arguments)]
    pub async fn orders_filtered(
        &self,
        user: u64,
        open_only: bool,
        contracts: Option<&[u32]>,
        side: Option<OptionSide>,
        before: u64,
        limit: usize,
    ) -> Result<Vec<OrderView>, ApiError> {
        self.client
            .orders_filtered(user, open_only, contracts, side, before, limit)
            .await
            .map_err(ledger_error)
    }

    /// All non-closed positions for one user on this target's ledger, across
    /// every contract configured there (#63d).
    pub async fn all_positions(&self, user: u64) -> Result<Vec<OptionPositionView>, ApiError> {
        self.client.positions(user).await.map_err(ledger_error)
    }

    /// Underlying-wide account, positions and aggregate margin snapshot
    /// (#63d), used without selecting a specific contract target.
    pub async fn underlying_account(
        &self,
        user: u64,
    ) -> Result<Option<matchengine_options_ledger::types::OptionUnderlyingAccountView>, ApiError>
    {
        let spec = self.contract().await?;
        self.client
            .account_underlying(user, spec.underlying_id)
            .await
            .map_err(ledger_error)
    }

    /// Replicated user-side fill history for this contract (#63e).
    #[allow(clippy::too_many_arguments)]
    pub async fn fills(
        &self,
        user: u64,
        order_id: Option<u128>,
        from_id: Option<u64>,
        start_time: Option<u64>,
        end_time: Option<u64>,
        limit: usize,
    ) -> Result<Vec<matchengine_options_ledger::types::OptionFillRecord>, ApiError> {
        self.client
            .fills(
                user,
                self.contract_id,
                order_id,
                from_id,
                start_time,
                end_time,
                limit,
            )
            .await
            .map_err(ledger_error)
    }

    /// One ledger-wide account snapshot: account, every position, orders,
    /// transfers, settlements and aggregate risk. The options page uses this
    /// instead of polling `/options/v1/state` once per contract target.
    pub async fn user_overview(
        &self,
        user: u64,
        order_limit: usize,
        transfer_limit: usize,
    ) -> Result<UserOverviewView, ApiError> {
        self.client
            .user_overview(user, 0, order_limit, transfer_limit)
            .await
            .map_err(ledger_error)
    }

    pub async fn user_state(&self, user: u64) -> Result<UserStateView, ApiError> {
        let spec = self.contract().await?;
        let mut view = self
            .client
            .user_state(user, spec.settlement_asset, self.contract_id, 128)
            .await
            .map_err(ledger_error)?;
        // The ledger read is account-wide. The BFF state endpoint is addressed
        // by one contract target, so return only that contract's position;
        // otherwise every target in a family returns the same position list
        // and the terminal's per-target merge shows N duplicates.
        view.positions
            .retain(|row| row.position.contract == self.contract_id);
        Ok(view)
    }

    /// One collateral bridge transfer by id, used by the unified wallet to
    /// wait for the source -> spot leg before creating the destination leg.
    pub async fn transfer(
        &self,
        transfer_id: u128,
    ) -> Result<Option<matchengine_options_ledger::types::BridgeTransfer>, ApiError> {
        self.client
            .bridge_transfer(transfer_id)
            .await
            .map_err(ledger_error)
    }

    pub async fn positions(&self, user: u64) -> Result<Vec<OptionPositionView>, ApiError> {
        let mut rows = self.user_state(user).await?.positions;
        rows.retain(|row| row.position.contract == self.contract_id);
        Ok(rows)
    }

    pub async fn margin(&self, user: u64) -> Result<Option<OptionAccountRisk>, ApiError> {
        self.client
            .risk(user, self.contract_id)
            .await
            .map_err(ledger_error)
    }

    pub async fn mark(
        &self,
    ) -> Result<Option<matchengine_options_ledger::types::OptionMark>, ApiError> {
        self.client
            .mark(self.contract_id)
            .await
            .map_err(ledger_error)
    }

    pub async fn risk_view(
        &self,
    ) -> Result<Option<matchengine_options_ledger::types::OptionRiskView>, ApiError> {
        self.client
            .contract_risk(self.contract_id)
            .await
            .map_err(ledger_error)
    }

    pub async fn settlement(
        &self,
    ) -> Result<Option<matchengine_options_ledger::types::ExpirySettlement>, ApiError> {
        self.client
            .settlement(self.contract_id)
            .await
            .map_err(ledger_error)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn margin_quote(
        &self,
        user: u64,
        side: OptionSide,
        price: Fixed,
        volume: Fixed,
        reduce_only: bool,
        margin_mode: MarginMode,
        leverage: u32,
    ) -> Result<OptionMarginQuote, ApiError> {
        let spec = self.contract_fresh().await?;
        let now = now_ms();
        self.ensure_contract_tradable(&spec, reduce_only, now, false)
            .await?;
        let side = match side {
            OptionSide::Buy => "buy",
            OptionSide::Sell => "sell",
        };
        let margin_mode = match margin_mode {
            MarginMode::Standard => "standard",
            MarginMode::MarketMaker => "market_maker",
        };
        let value = self
            .client
            .read_json(&format!(
                "margin_quote:{user}:{}:{side}:{price}:{volume}:{reduce_only}:{margin_mode}:{leverage}:{now}",
                self.contract_id,
            ))
            .await
            .map_err(ledger_error)?;
        if let Some(code) = value.get("error").and_then(|value| value.as_str())
            && let Some(code) = parse_option_error_code(code)
        {
            return Err(option_error(code));
        }
        serde_json::from_value(value)
            .map_err(|error| ApiError::decode(format!("options margin quote: {error}")))
    }

    /// Cancel every open order for `user` on this target's contract (optionally
    /// restricted to one side), walking cursor pages until every open order
    /// has an outcome. Each cancel is one durable `CancelOptionIntent`; a
    /// rejection is returned per order instead of aborting the call.
    pub async fn cancel_open_orders(
        &self,
        user: u64,
        side: Option<OptionSide>,
    ) -> Result<OptionsCancelReport, ApiError> {
        const PAGE: usize = 128;
        let mut report = OptionsCancelReport::default();
        let mut before_seq = u64::MAX;
        loop {
            let rows = self
                .client
                .orders_before(user, true, before_seq, PAGE)
                .await
                .map_err(ledger_error)?;
            let row_count = rows.len();
            let last_seq = rows.last().map(|view| view.order.created_seq);
            let mut cancellations = Vec::new();
            for view in rows {
                let order = view.order;
                if order.user != user
                    || order.contract != self.contract_id
                    || order.state.is_terminal()
                    || side.is_some_and(|wanted| wanted != order.side)
                {
                    continue;
                }
                let pending_cancel =
                    order.cancel_pending || matches!(view.cancel, Some(OutboxState::Pending));
                if pending_cancel {
                    report.pending.push(OptionsCancelOutcome {
                        order_id: order.id,
                        client_order_id: view.client_order_id.clone(),
                        engine_sequence: order.engine_sequence,
                        state: order.state,
                        cancel_pending: true,
                        code: 0,
                        msg: "cancel already pending".to_string(),
                    });
                    continue;
                }
                cancellations.push((
                    order.id,
                    view.client_order_id,
                    order.engine_sequence,
                    order.state,
                    order.cancel_pending,
                ));
            }
            if !cancellations.is_empty() {
                let commands: Vec<OptionCommand> = cancellations
                    .iter()
                    .map(|(order_id, ..)| OptionCommand::CancelOptionIntent {
                        order_id: *order_id,
                    })
                    .collect();
                let responses = self
                    .client
                    .submit_batch(&commands)
                    .await
                    .map_err(ledger_error)?;
                if responses.len() != cancellations.len() {
                    return Err(ApiError::decode(format!(
                        "options ledger batch returned {} responses for {} cancel commands",
                        responses.len(),
                        cancellations.len()
                    )));
                }
                for (
                    (order_id, client_order_id, engine_sequence, state, cancel_pending),
                    response,
                ) in cancellations.into_iter().zip(responses)
                {
                    match response.outcome {
                        OptionOutcome::Rejected { code } => {
                            report.errors.push(OptionsCancelOutcome {
                                order_id,
                                client_order_id,
                                engine_sequence,
                                state,
                                cancel_pending,
                                code: option_error_numeric(code),
                                msg: option_error_message(code),
                            });
                        }
                        OptionOutcome::Intent { state, .. } => {
                            // The cancel intent is durable. The dispatcher and
                            // ingestor finish the engine cancel asynchronously;
                            // report the order as accepted in `cancelled`.
                            let terminal = state.is_terminal();
                            report.cancelled.push(OptionsCancelOutcome {
                                order_id,
                                client_order_id,
                                engine_sequence,
                                state,
                                cancel_pending: !terminal,
                                code: 0,
                                msg: "cancel accepted".to_string(),
                            });
                        }
                        _ => {
                            report.cancelled.push(OptionsCancelOutcome {
                                order_id,
                                client_order_id,
                                engine_sequence,
                                state,
                                cancel_pending: !state.is_terminal(),
                                code: 0,
                                msg: "cancel accepted".to_string(),
                            });
                        }
                    }
                }
            }
            if row_count < PAGE {
                break;
            }
            match last_seq {
                Some(seq) if seq > 0 && seq < before_seq => before_seq = seq,
                _ => break,
            }
        }
        Ok(report)
    }

    /// Underlying id from the replicated contract (the pricer's chain key).
    pub async fn underlying_id(&self) -> Result<u32, ApiError> {
        Ok(self.contract().await?.underlying_id)
    }

    /// Off-ledger chain page. The pricer is authoritative for the full chain;
    /// without it the target contract is returned from replicated state.
    pub async fn chain(
        &self,
        limit: usize,
        offset: usize,
        expiry_ts: Option<u64>,
        right: Option<OptionRight>,
    ) -> Result<ChainPage, ApiError> {
        if let Some(pricer) = &self.pricer {
            return pricer.chain(limit, offset, expiry_ts, right).await;
        }
        let spec = self.contract().await?;
        if expiry_ts.is_some_and(|expiry| expiry != spec.expiry_ts)
            || right.is_some_and(|wanted| wanted != spec.right)
        {
            return Ok(ChainPage {
                total: 0,
                offset,
                limit: limit.clamp(1, 500),
                contracts: Vec::new(),
            });
        }
        let mark = self
            .client
            .mark(self.contract_id)
            .await
            .map_err(ledger_error)?;
        let checkpoint = self
            .client
            .risk_checkpoint(spec.underlying_id)
            .await
            .map_err(ledger_error)?;
        let row = matchengine_options_ledger::risk::ChainRow {
            contract: spec.contract_id,
            expiry_ts: spec.expiry_ts,
            right: spec.right,
            strike: spec.strike,
            bid: Fixed::ZERO,
            ask: Fixed::ZERO,
            last: Fixed::ZERO,
            mark: mark.map_or(Fixed::ZERO, |mark| mark.mark),
            iv: mark.map_or(Fixed::ZERO, |mark| mark.iv),
            bid_iv: None,
            ask_iv: None,
            greeks: Default::default(),
            open_interest: Fixed::ZERO,
            volume: Fixed::ZERO,
            stress_im_per_contract: mark.map_or(Fixed::ZERO, |mark| mark.stress_im_per_contract),
            stress_mm_per_contract: mark.map_or(Fixed::ZERO, |mark| mark.stress_mm_per_contract),
            ts_ms: checkpoint.as_ref().map_or(0, |checkpoint| checkpoint.ts_ms),
        };
        Ok(ChainPage {
            total: 1,
            offset: 0,
            limit: limit.clamp(1, 500),
            contracts: vec![row],
        })
    }

    fn new_order_id(&self, user: u64, client_order_id: Option<&str>) -> u128 {
        let counter = self.next_id.fetch_add(1, Ordering::Relaxed);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let mut hasher = blake3::Hasher::new();
        hasher.update(&user.to_le_bytes());
        hasher.update(&self.target.to_le_bytes());
        hasher.update(&counter.to_le_bytes());
        hasher.update(&now.to_le_bytes());
        if let Some(client_order_id) = client_order_id {
            hasher.update(client_order_id.as_bytes());
        }
        let hash = hasher.finalize();
        let id = u128::from_le_bytes(hash.as_bytes()[..16].try_into().expect("16-byte hash"))
            & ORDER_ID_MASK;
        id.max(1)
    }
}

/// Thin client for the off-ledger `options-pricer` HTTP read model.
#[derive(Clone)]
pub struct PricerClient {
    base: String,
    http: reqwest::Client,
    mark_cache: Arc<tokio::sync::Mutex<Option<(u32, Instant, PricerMark)>>>,
}

impl PricerClient {
    pub fn new(addr: &str) -> Result<Self, ApiError> {
        let base = if addr.starts_with("http://") || addr.starts_with("https://") {
            addr.trim_end_matches('/').to_string()
        } else {
            format!("http://{}", addr.trim_end_matches('/'))
        };
        let http = reqwest::Client::builder()
            .timeout(Duration::from_millis(1_500))
            .build()
            .map_err(|error| ApiError::decode(format!("pricer client: {error}")))?;
        Ok(Self {
            base,
            http,
            mark_cache: Arc::new(tokio::sync::Mutex::new(None)),
        })
    }

    pub async fn chain(
        &self,
        limit: usize,
        offset: usize,
        expiry_ts: Option<u64>,
        right: Option<OptionRight>,
    ) -> Result<ChainPage, ApiError> {
        let mut query = vec![
            ("limit".to_string(), limit.clamp(1, 500).to_string()),
            ("offset".to_string(), offset.to_string()),
        ];
        if let Some(expiry) = expiry_ts {
            query.push(("expiry_ts".to_string(), expiry.to_string()));
        }
        if let Some(right) = right {
            query.push((
                "right".to_string(),
                match right {
                    OptionRight::Call => "call",
                    OptionRight::Put => "put",
                }
                .to_string(),
            ));
        }
        let query = serde_urlencoded::to_string(query)
            .map_err(|error| ApiError::decode(format!("pricer query: {error}")))?;
        let response = self
            .http
            .get(format!("{}/v1/chain?{query}", self.base))
            .send()
            .await
            .map_err(|error| {
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "options_pricer_unavailable",
                    format!("pricer chain: {error}"),
                )
            })?;
        if !response.status().is_success() {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "options_pricer_unavailable",
                format!("pricer chain returned {}", response.status()),
            ));
        }
        let page = response
            .json::<PricerChainPage>()
            .await
            .map_err(|error| ApiError::decode(format!("decode pricer chain: {error}")))?;
        Ok(page.chain)
    }

    pub async fn mark(&self, underlying: u32) -> Result<PricerMark, ApiError> {
        {
            let cache = self.mark_cache.lock().await;
            if let Some((cached, fetched_at, mark)) = cache.as_ref()
                && *cached == underlying
                && fetched_at.elapsed() < PRICER_MARK_TTL
            {
                return Ok(mark.clone());
            }
        }
        let response = self
            .http
            .get(format!("{}/v1/mark/{underlying}", self.base))
            .send()
            .await
            .map_err(|error| {
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "options_pricer_unavailable",
                    format!("pricer mark: {error}"),
                )
            })?;
        if !response.status().is_success() {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "options_pricer_unavailable",
                format!("pricer mark returned {}", response.status()),
            ));
        }
        let mark = response
            .json::<PricerMark>()
            .await
            .map_err(|error| ApiError::decode(format!("decode pricer mark: {error}")))?;
        *self.mark_cache.lock().await = Some((underlying, Instant::now(), mark.clone()));
        Ok(mark)
    }
}

#[derive(Clone, Debug, Deserialize)]
struct PricerChainPage {
    chain: ChainPage,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PricerMark {
    pub underlying_price: Fixed,
    pub ts_ms: u64,
    pub healthy: bool,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default)]
    pub source_error: Option<String>,
    #[serde(default)]
    pub marks: Vec<PricerMarkEntry>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PricerMarkEntry {
    pub contract: u32,
    pub mark: Fixed,
    pub iv: Fixed,
    #[serde(default)]
    pub bid_iv: Option<Fixed>,
    #[serde(default)]
    pub ask_iv: Option<Fixed>,
    pub delta: Fixed,
    pub gamma: Fixed,
    pub vega: Fixed,
    pub theta: Fixed,
    pub rho: Fixed,
    pub stress_im_per_contract: Fixed,
    pub stress_mm_per_contract: Fixed,
}

/// Map a ledger error to the BFF status surface.
pub fn ledger_error(error: matchengine_options_ledger::client::ClientError) -> ApiError {
    match error {
        matchengine_options_ledger::client::ClientError::Status(status) => {
            if status.code() == tonic::Code::Unavailable
                || status.code() == tonic::Code::DeadlineExceeded
            {
                ApiError::unavailable(format!("options ledger: {status}"))
            } else {
                ApiError::decode(format!("options ledger: {status}"))
            }
        }
        matchengine_options_ledger::client::ClientError::Transport(message) => {
            ApiError::unavailable(format!("options ledger: {message}"))
        }
        other => ApiError::decode(format!("options ledger: {other}")),
    }
}

/// Parse a ledger option error code. Older ledger images serialize the enum
/// variant name (`StaleRisk`); newer/read-path clients use snake_case
/// (`stale_risk`). Accept both while the ledger train rolls forward.
fn parse_option_error_code(value: &str) -> Option<OptionErrorCode> {
    value.parse().ok().or_else(|| {
        serde_json::from_value::<OptionErrorCode>(serde_json::Value::String(value.to_string())).ok()
    })
}

fn option_error_status_and_kind(code: OptionErrorCode) -> (StatusCode, &'static str) {
    match code {
        OptionErrorCode::UnknownContract | OptionErrorCode::ContractClosed => {
            (StatusCode::BAD_REQUEST, "options_unknown_contract")
        }
        OptionErrorCode::UnknownOrder => (StatusCode::BAD_REQUEST, "options_unknown_order"),
        OptionErrorCode::UnknownTarget | OptionErrorCode::UnknownSequence => {
            (StatusCode::BAD_REQUEST, "options_unknown_target")
        }
        OptionErrorCode::InsufficientCollateral => {
            (StatusCode::BAD_REQUEST, "options_insufficient_collateral")
        }
        OptionErrorCode::InvalidOrder => (StatusCode::BAD_REQUEST, "options_invalid_order"),
        OptionErrorCode::DuplicateClientKey => {
            (StatusCode::CONFLICT, "options_duplicate_client_key")
        }
        OptionErrorCode::AmendPending | OptionErrorCode::NoPendingAmend => {
            (StatusCode::CONFLICT, "options_amend_pending")
        }
        OptionErrorCode::StaleRisk | OptionErrorCode::RiskCheckpointMissing => {
            (StatusCode::BAD_REQUEST, "options_stale_risk")
        }
        OptionErrorCode::InvalidRiskPolicy | OptionErrorCode::InvalidRiskCheckpoint => {
            (StatusCode::SERVICE_UNAVAILABLE, "options_risk_invalid")
        }
        OptionErrorCode::ContractNotTrading => {
            (StatusCode::BAD_REQUEST, "options_contract_not_trading")
        }
        OptionErrorCode::ContractNotExpired | OptionErrorCode::ExpiryAlreadySettled => {
            (StatusCode::BAD_REQUEST, "options_settlement")
        }
        OptionErrorCode::InvalidSettlementPrice => {
            (StatusCode::BAD_REQUEST, "options_settlement_price")
        }
        OptionErrorCode::TargetClosed | OptionErrorCode::AccountCloseOnly => {
            (StatusCode::BAD_REQUEST, "options_close_only")
        }
        OptionErrorCode::PositionLimit => (StatusCode::BAD_REQUEST, "options_position_limit"),
        OptionErrorCode::BridgeNotBacked => (StatusCode::BAD_REQUEST, "options_bridge_not_backed"),
        OptionErrorCode::QuoteExceeded => (StatusCode::BAD_REQUEST, "options_quote_exceeded"),
        OptionErrorCode::LeverageAboveCap => {
            (StatusCode::BAD_REQUEST, "options_leverage_above_cap")
        }
        OptionErrorCode::MarginTopUpRequired => (StatusCode::BAD_REQUEST, "options_margin_top_up"),
        _ => (StatusCode::BAD_REQUEST, "options_rejected"),
    }
}

fn option_error_message(code: OptionErrorCode) -> String {
    let (_, kind) = option_error_status_and_kind(code);
    // Include the stable error kind in the message too: Binance-style clients
    // classify terminal-order responses by the message text (for example
    // `options_unknown_order` after a fill races an amend/cancel).
    format!("options rejected: {} ({kind})", code.as_str())
}

pub fn option_error(code: OptionErrorCode) -> ApiError {
    let (status, kind) = option_error_status_and_kind(code);
    ApiError::new(status, kind, option_error_message(code))
}

pub fn parse_side(value: &str) -> Result<OptionSide, ApiError> {
    match value.to_ascii_uppercase().as_str() {
        "BUY" | "BID" => Ok(OptionSide::Buy),
        "SELL" | "ASK" => Ok(OptionSide::Sell),
        other => Err(ApiError::bad_request(format!(
            "invalid side {other:?}; expected BUY or SELL"
        ))),
    }
}

pub fn parse_margin_mode(value: Option<&str>, _leverage: u32) -> Result<MarginMode, ApiError> {
    match value.map(str::to_ascii_uppercase).as_deref() {
        None | Some("") | Some("MARGIN") | Some("STANDARD") | Some("CASH_SECURED") => {
            Ok(MarginMode::Standard)
        }
        Some("MARKET_MAKER") | Some("MM") => Ok(MarginMode::MarketMaker),
        Some(other) => Err(ApiError::bad_request(format!(
            "invalid marginMode {other:?}; expected MARGIN or MARKET_MAKER"
        ))),
    }
}

pub fn parse_tif(value: Option<&str>, post_only: bool) -> Result<TimeInForce, ApiError> {
    if post_only {
        return Ok(TimeInForce::Gtc);
    }
    match value.map(str::to_ascii_uppercase).as_deref() {
        None | Some("") | Some("GTC") => Ok(TimeInForce::Gtc),
        Some("IOC") => Ok(TimeInForce::Ioc),
        Some("FOK") => Ok(TimeInForce::Fok),
        Some("GTX") => Ok(TimeInForce::Gtc),
        Some(other) => Err(ApiError::bad_request(format!(
            "invalid timeInForce {other:?}; expected GTC, IOC, FOK or GTX"
        ))),
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

/// Binance option symbol `BASE-YYMMDD-STRIKE-C|P`.
pub fn option_api_symbol(underlying: &str, spec: &OptionContractSpec) -> String {
    option_symbol_parts(underlying, spec.expiry_ts, spec.strike, spec.right)
}

/// Symbol from the fields a chain row carries (no full contract needed).
pub fn option_symbol_parts(
    underlying: &str,
    expiry_ts: u64,
    strike: Fixed,
    right: OptionRight,
) -> String {
    let base = underlying_base(underlying);
    let expiry = yymmdd(expiry_ts);
    let strike = strike_text(strike);
    let right = match right {
        OptionRight::Call => "C",
        OptionRight::Put => "P",
    };
    format!("{base}-{expiry}-{strike}-{right}")
}

/// Contract family group name (`QQQ-261225`) used by the target catalog.
pub fn option_group(underlying: &str, expiry_ts: u64) -> String {
    format!("{}-{}", underlying_base(underlying), yymmdd(expiry_ts))
}

/// The underlying base code (`QQQ` for `QQQUSD`, `QQQ`, or `qqq/usd`).
pub fn underlying_base(value: &str) -> String {
    let compact: String = value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_uppercase();
    for suffix in ["USDT", "USDC", "USD"] {
        if compact.len() > suffix.len() && compact.ends_with(suffix) {
            return compact[..compact.len() - suffix.len()].to_string();
        }
    }
    compact
}

/// Binance `underlying` field (`QQQUSD` for the QQQ/USD reference).
pub fn api_underlying(value: &str) -> String {
    let compact: String = value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_uppercase();
    if compact.ends_with("USD") || compact.ends_with("USDT") || compact.ends_with("USDC") {
        compact
    } else {
        format!("{compact}USD")
    }
}

/// Parse `BASE-YYMMDD-STRIKE-C|P` and verify it against a replicated contract.
pub fn parse_option_symbol(
    symbol: &str,
    underlying: &str,
    spec: &OptionContractSpec,
) -> Result<(), ApiError> {
    let expected = option_api_symbol(underlying, spec);
    if symbol.eq_ignore_ascii_case(&expected) {
        return Ok(());
    }
    let mut parts = symbol.split('-');
    let (Some(base), Some(_date), Some(_strike), Some(right), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err(ApiError::bad_request(format!(
            "invalid option symbol {symbol:?}"
        )));
    };
    if !base.eq_ignore_ascii_case(&underlying_base(underlying)) {
        return Err(ApiError::bad_request(format!(
            "unknown underlying in symbol {symbol:?}"
        )));
    }
    let right = match right.to_ascii_uppercase().as_str() {
        "C" | "CALL" => "C",
        "P" | "PUT" => "P",
        _ => {
            return Err(ApiError::bad_request(format!(
                "invalid option right in symbol {symbol:?}"
            )));
        }
    };
    let expected_right = match spec.right {
        OptionRight::Call => "C",
        OptionRight::Put => "P",
    };
    if right != expected_right {
        return Err(ApiError::bad_request(format!(
            "symbol {symbol:?} does not match contract right"
        )));
    }
    Ok(())
}

/// Binance-shaped lifecycle status for a ledger intent. `PENDING_CANCEL` and
/// `PENDING_AMEND` take precedence while the order is still live.
pub fn binance_lifecycle_status(
    state: OrderState,
    cancel_pending: bool,
    pending_amend: bool,
) -> &'static str {
    if !state.is_terminal() {
        if cancel_pending {
            return "PENDING_CANCEL";
        }
        if pending_amend {
            return "PENDING_AMEND";
        }
    }
    binance_order_status(state)
}

/// Explicit lifecycle enum shared with the BFF (`#63b`).
pub fn binance_order_status(state: OrderState) -> &'static str {
    match state {
        OrderState::PendingSubmit => "PENDING_NEW",
        OrderState::Open => "NEW",
        OrderState::PartiallyFilled => "PARTIALLY_FILLED",
        OrderState::Filled => "FILLED",
        OrderState::Cancelled => "CANCELED",
        OrderState::Rejected => "REJECTED",
        OrderState::Expired => "EXPIRED",
        OrderState::Unknown => "PENDING_NEW",
    }
}

pub fn binance_order_side(side: OptionSide) -> &'static str {
    match side {
        OptionSide::Buy => "BUY",
        OptionSide::Sell => "SELL",
    }
}

pub fn strike_text(strike: Fixed) -> String {
    strike.to_string()
}

/// Convert Unix milliseconds to `YYMMDD` (UTC).
pub fn yymmdd(ts_ms: u64) -> String {
    let (year, month, day) = civil_from_days((ts_ms / 86_400_000) as i64);
    format!("{:02}{:02}{:02}", year % 100, month, day)
}

/// Howard Hinnant's days-from-civil inverse, valid for the Unix epoch range.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use matchengine_options_ledger::types::ExerciseStyle;
    use matchengine_options_ledger::types::SettlementStyle;

    fn spec(right: OptionRight) -> OptionContractSpec {
        OptionContractSpec {
            contract_id: 7,
            target: 1,
            symbol_id: 1,
            underlying_id: 1,
            contract_multiplier: Fixed::from_units(100),
            quote_asset: 2,
            settlement_asset: 2,
            premium_asset: 2,
            // 2026-12-25T00:00:00Z
            expiry_ts: 1_798_156_800_000,
            last_trade_ts: 1_798_070_400_000,
            settlement_ts: 1_798_243_200_000,
            strike: Fixed::from_units(500),
            right,
            exercise_style: ExerciseStyle::European,
            settlement_style: SettlementStyle::Cash,
            price_tick: Fixed::from_units(1) / Fixed::from_units(100),
            qty_step: Fixed::from_units(1),
            min_order: Fixed::from_units(1),
            max_order: Fixed::from_units(1_000),
            max_position: Fixed::from_units(1_000),
            max_exercise: Fixed::from_units(1_000),
            status: ContractStatus::Trading,
            auto_exercise: true,
            price_band_bps: 500,
            max_leverage: 5,
            margin_tiers: Vec::new(),
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            exercise_fee_rate: Fixed::ZERO,
            settlement_fee_rate: Fixed::ZERO,
            insurance_pool: 1,
        }
    }

    #[test]
    fn option_symbols_match_the_binance_shape() {
        let call = spec(OptionRight::Call);
        assert_eq!("QQQ-261225-500-C", option_api_symbol("QQQUSD", &call));
        assert_eq!("QQQ-261225-500-C", option_api_symbol("qqq", &call));
        parse_option_symbol("QQQ-261225-500-C", "QQQUSD", &call).unwrap();
        parse_option_symbol("qqq-261225-500-c", "QQQ", &call).unwrap();
        let put = spec(OptionRight::Put);
        assert_eq!("QQQ-261225-500-P", option_api_symbol("QQQ", &put));
        assert!(parse_option_symbol("QQQ-261225-500-C", "QQQ", &put).is_err());
        assert!(parse_option_symbol("SPY-261225-500-P", "QQQ", &put).is_err());
        assert!(parse_option_symbol("not-a-symbol", "QQQ", &put).is_err());
    }

    #[test]
    fn underlying_and_status_helpers_are_stable() {
        assert_eq!("QQQ", underlying_base("QQQUSD"));
        assert_eq!("QQQ", underlying_base("qqq/usd"));
        assert_eq!("BTC", underlying_base("BTCUSDT"));
        assert_eq!("QQQUSD", api_underlying("QQQ"));
        assert_eq!("BTCUSDT", api_underlying("btc/usdt"));
        assert_eq!(
            "PENDING_NEW",
            binance_order_status(OrderState::PendingSubmit)
        );
        assert_eq!("NEW", binance_order_status(OrderState::Open));
        assert_eq!(
            "PARTIALLY_FILLED",
            binance_order_status(OrderState::PartiallyFilled)
        );
        assert_eq!("FILLED", binance_order_status(OrderState::Filled));
        assert_eq!("CANCELED", binance_order_status(OrderState::Cancelled));
        assert_eq!("REJECTED", binance_order_status(OrderState::Rejected));
        assert_eq!("EXPIRED", binance_order_status(OrderState::Expired));
        assert_eq!(
            "PENDING_CANCEL",
            binance_lifecycle_status(OrderState::Open, true, false)
        );
        assert_eq!(
            "PENDING_AMEND",
            binance_lifecycle_status(OrderState::Open, false, true)
        );
    }

    #[test]
    fn api_inputs_validate_like_binance() {
        assert_eq!(OptionSide::Buy, parse_side("buy").unwrap());
        assert_eq!(OptionSide::Sell, parse_side("SELL").unwrap());
        assert!(parse_side("hold").is_err());
        assert_eq!(MarginMode::Standard, parse_margin_mode(None, 5).unwrap());
        assert_eq!(
            MarginMode::MarketMaker,
            parse_margin_mode(Some("market_maker"), 8).unwrap()
        );
        assert!(parse_margin_mode(Some("portfolio"), 5).is_err());
        assert_eq!(TimeInForce::Gtc, parse_tif(None, false).unwrap());
        assert_eq!(TimeInForce::Ioc, parse_tif(Some("ioc"), false).unwrap());
        assert_eq!(TimeInForce::Fok, parse_tif(Some("FOK"), false).unwrap());
        assert_eq!(TimeInForce::Gtc, parse_tif(Some("GTX"), false).unwrap());
        assert_eq!(TimeInForce::Gtc, parse_tif(Some("IOC"), true).unwrap());
        assert!(parse_tif(Some("DAY"), false).is_err());
    }

    #[test]
    fn expiry_dates_convert_to_utc_yymmdd() {
        assert_eq!("261225", yymmdd(1_798_156_800_000));
        assert_eq!("250121", yymmdd(1_737_417_600_000));
        assert_eq!("700101", yymmdd(0));
        // A leap day and the day after.
        assert_eq!("240229", yymmdd(1_709_164_800_000));
        assert_eq!("240301", yymmdd(1_709_251_200_000));
    }

    #[test]
    fn option_error_mapping_is_specific() {
        let stale = option_error(OptionErrorCode::StaleRisk);
        assert_eq!(StatusCode::BAD_REQUEST, stale.status);
        assert_eq!("options_stale_risk", stale.kind);
        let missing = option_error(OptionErrorCode::RiskCheckpointMissing);
        assert_eq!("options_stale_risk", missing.kind);
        let unknown = option_error(OptionErrorCode::UnknownOrder);
        assert_eq!("options_unknown_order", unknown.kind);
        assert!(
            unknown.message.contains("options_unknown_order"),
            "{}",
            unknown.message
        );
        let margin = option_error(OptionErrorCode::InsufficientCollateral);
        assert_eq!("options_insufficient_collateral", margin.kind);
    }

    #[test]
    fn option_error_codes_accept_variant_and_snake_case() {
        assert_eq!(
            Some(OptionErrorCode::StaleRisk),
            parse_option_error_code("stale_risk")
        );
        assert_eq!(
            Some(OptionErrorCode::StaleRisk),
            parse_option_error_code("StaleRisk")
        );
        assert_eq!(
            Some(OptionErrorCode::InsufficientCollateral),
            parse_option_error_code("InsufficientCollateral")
        );
        assert_eq!(None, parse_option_error_code("not_an_error"));
    }

    #[tokio::test]
    async fn target_phase_gate_blocks_new_risk_after_close_only() {
        for (phase, allowed) in [
            ("", true),
            ("trading", true),
            ("listed", true),
            ("ready", true),
            ("feed_pending", true),
            ("close_only", false),
            ("expired", false),
            ("settling", false),
            ("settled", false),
            ("delisted", false),
        ] {
            let enforcement =
                OptionsEnforcement::new("127.0.0.1:1", None, 1, 1, phase.to_string()).unwrap();
            assert_eq!(allowed, enforcement.target_accepts_new_risk(), "{phase}");
        }
    }

    #[test]
    fn pricer_wire_shapes_decode() {
        let chain: PricerChainPage = serde_json::from_value(serde_json::json!({
            "chain": {"total": 1, "offset": 0, "limit": 1, "contracts": []}
        }))
        .unwrap();
        assert_eq!(1, chain.chain.total);
        assert_eq!(0, chain.chain.offset);
        let mark: PricerMark = serde_json::from_value(serde_json::json!({
            "underlyingPrice": "100",
            "tsMs": 7,
            "healthy": true,
            "marks": []
        }))
        .unwrap();
        assert_eq!(100.0, mark.underlying_price.to_f64());
        assert_eq!(7, mark.ts_ms);
    }
}
