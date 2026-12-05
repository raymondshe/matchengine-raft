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
use matchengine_perp_ledger::types::InstrumentSpec;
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
    ) -> Result<PerpIntent, ApiError> {
        let hold_amount = economics.freeze.amount;
        if hold_amount <= Fixed::ZERO {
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
            reduce_only: false,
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
        other => ApiError::bad_request(other.as_str()),
    }
}

fn perp_side(side: OrderSide) -> matchengine_perp_ledger::types::OrderSide {
    match side {
        OrderSide::Buy => matchengine_perp_ledger::types::OrderSide::Buy,
        OrderSide::Sell => matchengine_perp_ledger::types::OrderSide::Sell,
    }
}
