//! Spot-ledger adapter for the shared collateral-bridge worker.
//!
//! The bridge worker itself lives in `matchengine-ledger-kit`; this module
//! supplies the spot ledger's `Deposit`/`Withdraw` mapping so the perpetual
//! and options bridge workers share one implementation.

use anyhow::Context;
use async_trait::async_trait;
use matchengine_ledger_kit::bridge::BridgeAmount;
use matchengine_ledger_kit::bridge::BridgeSpotAccount;
use matchengine_ledger_kit::bridge::SpotBridgeClient;
use matchengine_ledger_kit::bridge::SpotMoveOutcome;
use matchengine_raft::order_book::Fixed;

use crate::client::ClientError;
use crate::client::LedgerClient;
use crate::types::LedgerCommand;
use crate::types::LedgerErrorCode;
use crate::types::LedgerOutcome;

#[async_trait]
impl SpotBridgeClient<Fixed> for LedgerClient {
    type Error = ClientError;

    async fn connect_spot(addr: &str) -> anyhow::Result<Self> {
        LedgerClient::connect_uri(addr)
            .await
            .with_context(|| format!("connect spot ledger {addr}"))
    }

    async fn spot_account(
        &mut self,
        user: u64,
        asset: u32,
    ) -> Result<BridgeSpotAccount<Fixed>, ClientError> {
        let account = LedgerClient::account(self, user, asset).await?;
        Ok(BridgeSpotAccount {
            available: account.available,
            held: account.held,
        })
    }

    async fn spot_move(
        &mut self,
        user: u64,
        asset: u32,
        amount: Fixed,
        deposit: bool,
        external_ref: u128,
    ) -> Result<SpotMoveOutcome, ClientError> {
        let command = if deposit {
            LedgerCommand::Deposit {
                user,
                asset,
                amount,
                external_ref,
            }
        } else {
            LedgerCommand::Withdraw {
                user,
                asset,
                amount,
                external_ref,
            }
        };
        let response = LedgerClient::submit(self, &command).await?;
        Ok(match response.outcome {
            LedgerOutcome::Applied { .. } => SpotMoveOutcome::Applied,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::DuplicateExternalRef,
            } => SpotMoveOutcome::Duplicate,
            LedgerOutcome::Rejected { code } => SpotMoveOutcome::Rejected {
                code: code.as_str().to_string(),
            },
            other => SpotMoveOutcome::Unexpected {
                debug: format!("{other:?}"),
            },
        })
    }
}

// Keep the trait bound checked even if the blanket `BridgeAmount` impl changes.
const _: fn() = || {
    fn assert_bridge_amount<T: BridgeAmount>() {}
    assert_bridge_amount::<Fixed>();
};
