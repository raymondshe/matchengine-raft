//! Collateral-bridge worker.
//!
//! The worker moves the collateral asset between the spot ledger and the
//! delivery ledger. The spot side deliberately uses the existing
//! `Deposit`/`Withdraw` commands:
//!
//! - spot -> escrow is `Withdraw(user)` followed by `Deposit(escrow_user)`;
//! - escrow -> spot is `Withdraw(escrow_user)` followed by `Deposit(user)`.
//!
//! Both spot commands are idempotent by `(kind, external_ref)`, and the
//! delivery credit/debit is idempotent by `transfer_id`. A durable transfer
//! table in the delivery ledger records the stage, so a crash between any
//! two commands resumes without moving funds twice. The escrow account is a
//! reserved spot user id; the spot ledger's wire/snapshot version does not
//! change.
//!
//! The state machine lives in `matchengine-ledger-kit`; this module binds the
//! delivery types and leader-aware client to it.

use anyhow::Context;
use async_trait::async_trait;
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger_kit::bridge::AdvanceOutcome;
use matchengine_ledger_kit::bridge::BackingOutcome;
use matchengine_ledger_kit::bridge::BridgeBeginOutcome;
use matchengine_ledger_kit::bridge::BridgeProductClient;
use matchengine_ledger_kit::bridge::BridgeStatsView;
use matchengine_raft::order_book::Fixed;

use crate::client::ClientError;
use crate::client::DeliveryLedgerClient;
use crate::types::BridgeDirection;
use crate::types::BridgeState;
use crate::types::BridgeTransfer;
use crate::types::DeliveryOutcome;

pub use matchengine_ledger_kit::bridge::BridgeWorkerStats;
pub use matchengine_ledger_kit::bridge::now_ms;

/// Reconciliation report for the delivery bridge.
pub type BridgeReconcile = matchengine_ledger_kit::bridge::BridgeReconcile<Fixed>;

/// One bridge worker. Multiple workers are safe: every spot/delivery leg is
/// idempotent, and the transfer table only accepts the next legal state.
pub type BridgeWorker =
    matchengine_ledger_kit::bridge::BridgeWorker<DeliveryLedgerClient, LedgerClient>;

#[async_trait]
impl BridgeProductClient for DeliveryLedgerClient {
    type Amount = Fixed;
    type Transfer = BridgeTransfer;
    type Direction = BridgeDirection;
    type State = BridgeState;
    type Error = ClientError;

    const PRODUCT: &'static str = "delivery";
    const LEDGER_LABEL: &'static str = "delivery ledger";

    fn transfer_id(transfer: &Self::Transfer) -> u128 {
        transfer.transfer_id
    }

    fn transfer_user(transfer: &Self::Transfer) -> u64 {
        transfer.user
    }

    fn transfer_asset(transfer: &Self::Transfer) -> u32 {
        transfer.asset
    }

    fn transfer_amount(transfer: &Self::Transfer) -> Self::Amount {
        transfer.amount
    }

    fn transfer_direction(transfer: &Self::Transfer) -> Self::Direction {
        transfer.direction
    }

    fn transfer_state(transfer: &Self::Transfer) -> Self::State {
        transfer.state
    }

    fn transfer_updated_ms(transfer: &Self::Transfer) -> u64 {
        transfer.updated_ms
    }

    fn bridge_external_ref(transfer_id: u128) -> u128 {
        crate::types::bridge_external_ref(transfer_id)
    }

    fn is_deposit(direction: Self::Direction) -> bool {
        matches!(direction, BridgeDirection::Deposit)
    }

    fn direction_label(direction: Self::Direction) -> &'static str {
        direction.as_str()
    }

    fn pending_state() -> Self::State {
        BridgeState::Pending
    }

    fn spot_source_applied_state() -> Self::State {
        BridgeState::SpotSourceApplied
    }

    fn spot_destination_applied_state() -> Self::State {
        BridgeState::SpotDestinationApplied
    }

    fn product_applied_state() -> Self::State {
        BridgeState::DeliveryApplied
    }

    fn complete_state() -> Self::State {
        BridgeState::Complete
    }

    fn is_terminal(state: Self::State) -> bool {
        state.is_terminal()
    }

    fn state_label(state: Self::State) -> &'static str {
        state.as_str()
    }

    async fn connect_product(addr: &str) -> anyhow::Result<Self> {
        DeliveryLedgerClient::connect_lazy_uri(addr)
            .with_context(|| format!("connect delivery ledger {addr}"))
    }

    async fn pending_bridge_transfers(
        &self,
        limit: usize,
    ) -> Result<Vec<Self::Transfer>, Self::Error> {
        DeliveryLedgerClient::pending_bridge_transfers(self, limit).await
    }

    async fn begin_bridge_transfer(
        &self,
        transfer_id: u128,
        user: u64,
        asset: u32,
        amount: Self::Amount,
        deposit: bool,
        now_ms: u64,
    ) -> Result<BridgeBeginOutcome, Self::Error> {
        let direction = if deposit {
            BridgeDirection::Deposit
        } else {
            BridgeDirection::Withdraw
        };
        let response = DeliveryLedgerClient::begin_bridge_transfer(
            self,
            transfer_id,
            user,
            asset,
            amount,
            direction,
            now_ms,
        )
        .await?;
        Ok(match response.outcome {
            DeliveryOutcome::Rejected { code } => BridgeBeginOutcome {
                seq: response.seq,
                rejected_code: Some(code.as_str().to_string()),
            },
            _ => BridgeBeginOutcome {
                seq: response.seq,
                rejected_code: None,
            },
        })
    }

    async fn bridge_transfer(
        &self,
        transfer_id: u128,
    ) -> Result<Option<Self::Transfer>, Self::Error> {
        DeliveryLedgerClient::bridge_transfer(self, transfer_id).await
    }

    async fn bridge_transfers(
        &self,
        state: &str,
        limit: usize,
    ) -> Result<Vec<Self::Transfer>, Self::Error> {
        DeliveryLedgerClient::bridge_transfers(self, state, limit).await
    }

    async fn credit_collateral(
        &self,
        transfer_id: u128,
        user: u64,
        asset: u32,
        amount: Self::Amount,
    ) -> Result<matchengine_ledger_kit::bridge::CollateralOutcome, Self::Error> {
        let response =
            DeliveryLedgerClient::credit_collateral(self, transfer_id, user, asset, amount).await?;
        Ok(map_collateral_outcome(response.outcome))
    }

    async fn debit_collateral(
        &self,
        transfer_id: u128,
        user: u64,
        asset: u32,
        amount: Self::Amount,
    ) -> Result<matchengine_ledger_kit::bridge::CollateralOutcome, Self::Error> {
        let response =
            DeliveryLedgerClient::debit_collateral(self, transfer_id, user, asset, amount).await?;
        Ok(map_collateral_outcome(response.outcome))
    }

    async fn advance_bridge_transfer(
        &self,
        transfer_id: u128,
        to: Self::State,
        now_ms: u64,
    ) -> Result<AdvanceOutcome<Self::State>, Self::Error> {
        let response =
            DeliveryLedgerClient::advance_bridge_transfer(self, transfer_id, to, now_ms).await?;
        Ok(match response.outcome {
            DeliveryOutcome::BridgeTransfer { state, .. } => AdvanceOutcome::Advanced { state },
            DeliveryOutcome::Rejected { code } => AdvanceOutcome::Rejected {
                code: code.as_str().to_string(),
            },
            other => AdvanceOutcome::Unexpected {
                debug: format!("{other:?}"),
            },
        })
    }

    async fn fail_bridge_transfer(
        &self,
        transfer_id: u128,
        reason: &str,
        now_ms: u64,
    ) -> Result<(), Self::Error> {
        let _ =
            DeliveryLedgerClient::fail_bridge_transfer(self, transfer_id, reason, now_ms).await?;
        Ok(())
    }

    async fn bridge_liability(&self, asset: u32) -> Result<Self::Amount, Self::Error> {
        DeliveryLedgerClient::bridge_liability(self, asset).await
    }

    async fn bridge_stats(&self) -> Result<BridgeStatsView, Self::Error> {
        let stats = DeliveryLedgerClient::bridge_stats(self).await?;
        Ok(BridgeStatsView {
            pending: stats.pending,
            failed: stats.failed,
        })
    }

    async fn set_bridge_backing(
        &self,
        asset: u32,
        spot_escrow: Self::Amount,
        liability: Self::Amount,
        reason: &str,
        now_ms: u64,
    ) -> Result<BackingOutcome, Self::Error> {
        let response = DeliveryLedgerClient::set_bridge_backing(
            self,
            asset,
            spot_escrow,
            liability,
            reason,
            now_ms,
        )
        .await?;
        Ok(match response.outcome {
            DeliveryOutcome::BridgeBacking { backed, .. } => BackingOutcome::Recorded { backed },
            other => BackingOutcome::Unexpected {
                debug: format!("{other:?}"),
            },
        })
    }
}

fn map_collateral_outcome(
    outcome: DeliveryOutcome,
) -> matchengine_ledger_kit::bridge::CollateralOutcome {
    use matchengine_ledger_kit::bridge::CollateralOutcome;
    match outcome {
        DeliveryOutcome::Applied { .. } => CollateralOutcome::Applied,
        DeliveryOutcome::Rejected { code } => CollateralOutcome::Rejected {
            code: code.as_str().to_string(),
        },
        other => CollateralOutcome::Unexpected {
            debug: format!("{other:?}"),
        },
    }
}
