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

use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use actix_web::http::StatusCode;

use matchengine_perp_ledger::client::ClientError as PerpClientError;
use matchengine_perp_ledger::client::PerpLedgerClient;
use matchengine_perp_ledger::types::AccountView;
use matchengine_perp_ledger::types::BridgeDirection;
use matchengine_perp_ledger::types::BridgeTransfer;
use matchengine_perp_ledger::types::InstrumentSpec;
use matchengine_perp_ledger::types::OrderIntent;
use matchengine_perp_ledger::types::OrderState;
use matchengine_perp_ledger::types::OrderView;
use matchengine_perp_ledger::types::PerpCommand;
use matchengine_perp_ledger::types::PerpErrorCode;
use matchengine_perp_ledger::types::PerpOutcome;
use matchengine_perp_ledger::types::PerpResponse;
use matchengine_perp_ledger::types::PositionView;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;

use crate::freeze::OrderEconomics;
use crate::state::ApiError;

pub struct PerpEnforcement {
    client: PerpLedgerClient,
    target: u64,
    instrument: u32,
    engine_id: u64,
    next_id: AtomicU64,
}

#[derive(Debug, Clone, Copy)]
pub struct PerpIntent {
    pub order_id: u128,
    pub state: OrderState,
}

impl PerpEnforcement {
    pub fn new(addr: &str, target: u64, instrument: u32, engine_id: u64) -> Result<Self, ApiError> {
        let client = PerpLedgerClient::connect_lazy_uri(addr)
            .map_err(|error| ApiError::decode(format!("perp ledger client: {error}")))?;
        Ok(Self {
            client,
            target,
            instrument,
            engine_id,
            next_id: AtomicU64::new(1),
        })
    }

    pub fn instrument_id(&self) -> u32 {
        self.instrument
    }

    pub fn target(&self) -> u64 {
        self.target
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
        let command = PerpCommand::PlacePerpIntent {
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
        };
        let response = self
            .client
            .submit(&command)
            .await
            .map_err(perp_client_error)?;
        match response.outcome {
            PerpOutcome::Intent {
                order_id, state, ..
            } => Ok(PerpIntent { order_id, state }),
            PerpOutcome::Rejected { code } => Err(perp_error(code)),
            other => Err(ApiError::decode(format!(
                "unexpected perp PlacePerpIntent response: {other:?}"
            ))),
        }
    }

    pub async fn bind(&self, order_id: u128, engine_sequence: u64) -> Result<(), ApiError> {
        self.expect_ok(
            self.client
                .bind(order_id, self.engine_id, engine_sequence)
                .await,
            "BindPerpOrder",
        )
        .await
    }

    pub async fn reject(&self, order_id: u128) -> Result<(), ApiError> {
        self.expect_ok(self.client.reject(order_id).await, "RejectPerpOrder")
            .await
    }

    pub async fn cancel_intent(&self, order_id: u128) -> Result<(), ApiError> {
        self.expect_ok(
            self.client.cancel_intent(order_id).await,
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
        self.expect_ok(
            self.client
                .amend_intent(order_id, new_price, new_open_volume, new_hold_amount)
                .await,
            "AmendPerpIntent",
        )
        .await
    }

    /// Preserve the existing fee/price-improvement reserve ratio when sizing
    /// the amended hold. The ledger still validates the required initial
    /// margin.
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
        let current_notional = intent.price * intent.open_volume();
        let new_notional = new_price * new_open_volume;
        let current_required = spec
            .initial_margin(current_notional, intent.leverage)
            .ok_or_else(|| ApiError::bad_request("invalid current perp margin terms"))?;
        let new_required = spec
            .initial_margin(new_notional, intent.leverage)
            .ok_or_else(|| ApiError::bad_request("invalid amended perp margin terms"))?;
        let scale = if current_required > Fixed::ZERO {
            intent
                .hold_amount
                .checked_div(current_required)
                .unwrap_or(Fixed::from_units(1))
        } else {
            Fixed::from_units(1)
        };
        Ok((new_required * scale).max(Fixed::from_units(1)))
    }

    pub async fn cancel_order(&self, order_id: u128) -> Result<(), ApiError> {
        self.expect_ok(self.client.cancel_order(order_id).await, "CancelPerpOrder")
            .await
    }

    pub async fn order(&self, order_id: u128) -> Result<Option<OrderView>, ApiError> {
        self.client.order(order_id).await.map_err(perp_client_error)
    }

    pub async fn order_by_sequence(&self, sequence: u64) -> Result<Option<OrderView>, ApiError> {
        self.client
            .order_by_sequence(self.target, sequence)
            .await
            .map_err(perp_client_error)
    }

    pub async fn account(&self, user: u64, asset: u32) -> Result<AccountView, ApiError> {
        self.client
            .account(user, asset)
            .await
            .map_err(perp_client_error)
    }

    pub async fn instrument(&self) -> Result<Option<InstrumentSpec>, ApiError> {
        self.client
            .instrument(self.instrument)
            .await
            .map_err(perp_client_error)
    }

    pub async fn positions(&self, user: u64) -> Result<Vec<PositionView>, ApiError> {
        self.client.positions(user).await.map_err(perp_client_error)
    }

    pub async fn mark(
        &self,
    ) -> Result<Option<matchengine_perp_ledger::types::MarkPoint>, ApiError> {
        self.client
            .mark(self.instrument)
            .await
            .map_err(perp_client_error)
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
        let response = self
            .client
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
            PerpOutcome::BridgeTransfer { .. } => self
                .client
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

    /// Recent transfers for one user, newest first.
    pub async fn transfers(
        &self,
        user: u64,
        limit: usize,
    ) -> Result<Vec<BridgeTransfer>, ApiError> {
        let mut transfers = self
            .client
            .bridge_transfers("all", limit.clamp(1, 256))
            .await
            .map_err(perp_client_error)?;
        transfers.retain(|transfer| transfer.user == user);
        transfers.sort_by(|left, right| {
            (right.created_ms, right.transfer_id).cmp(&(left.created_ms, left.transfer_id))
        });
        Ok(transfers)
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
