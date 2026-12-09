//! Collateral-bridge worker.
//!
//! The bridge moves USDT between the spot ledger and the option ledger. The spot
//! side deliberately uses the existing `Deposit`/`Withdraw` commands:
//!
//! - spot -> escrow is `Withdraw(user)` followed by `Deposit(escrow_user)`;
//! - escrow -> spot is `Withdraw(escrow_user)` followed by `Deposit(user)`.
//!
//! Both spot commands are idempotent by `(kind, external_ref)`, and the option
//! credit/debit is idempotent by `transfer_id`. A durable transfer table in the
//! option ledger records the stage, so a crash between any two commands resumes
//! without moving funds twice. The escrow account is a reserved spot user id;
//! the spot ledger's wire/snapshot version does not change.

use std::future::Future;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use matchengine_ledger::client::ClientError as SpotClientError;
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::types::LedgerCommand;
use matchengine_ledger::types::LedgerErrorCode;
use matchengine_ledger::types::LedgerOutcome;
use matchengine_raft::order_book::Fixed;
use tokio::time::sleep;
use tracing::info;
use tracing::warn;

use crate::client::ClientError as OptionClientError;
use crate::client::OptionLedgerClient;
use crate::types::AssetId;
use crate::types::BridgeDirection;
use crate::types::BridgeState;
use crate::types::BridgeTransfer;
use crate::types::OptionOutcome;
use crate::types::TransferId;
use crate::types::UserId;
use crate::types::bridge_external_ref;

const MAX_REASON: usize = 512;

#[derive(Debug, Clone, Copy, Default)]
pub struct BridgeWorkerStats {
    /// Transfer steps attempted.
    pub steps: u64,
    pub completed: u64,
    pub failed: u64,
    pub failures: u64,
    pub reconciliations: u64,
    pub stuck: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BridgeReconcile {
    pub spot_escrow: Fixed,
    pub liability: Fixed,
    pub backed: bool,
    pub pending: u64,
    pub failed: u64,
    pub stuck: u64,
}

/// A worker failure that must either be retried (transport/leader change) or
/// fail the transfer permanently (a spot/option business rejection).
#[derive(Debug)]
enum StepError {
    Retry(String),
    Fatal(String),
}

impl From<OptionClientError> for StepError {
    fn from(error: OptionClientError) -> Self {
        Self::Retry(error.to_string())
    }
}

impl From<SpotClientError> for StepError {
    fn from(error: SpotClientError) -> Self {
        Self::Retry(error.to_string())
    }
}

/// One bridge worker. Multiple workers are safe: every spot/option leg is
/// idempotent, and the transfer table only accepts the next legal state.
pub struct BridgeWorker {
    option: OptionLedgerClient,
    spot: LedgerClient,
    escrow_user: UserId,
    asset: AssetId,
    poll: Duration,
    limit: usize,
    reconcile_every: Duration,
    stuck_after: Duration,
    stats: BridgeWorkerStats,
}

impl BridgeWorker {
    pub fn new(
        option: OptionLedgerClient,
        spot: LedgerClient,
        escrow_user: UserId,
        asset: AssetId,
    ) -> Self {
        Self {
            option,
            spot,
            escrow_user,
            asset,
            poll: Duration::from_millis(250),
            limit: 64,
            reconcile_every: Duration::from_secs(10),
            stuck_after: Duration::from_secs(60),
            stats: BridgeWorkerStats::default(),
        }
    }

    pub async fn connect(
        options_addr: &str,
        spot_addr: &str,
        escrow_user: UserId,
        asset: AssetId,
    ) -> Result<Self> {
        let option = OptionLedgerClient::connect_lazy_uri(options_addr)
            .with_context(|| format!("connect option ledger {options_addr}"))?;
        let spot = LedgerClient::connect_uri(spot_addr)
            .await
            .with_context(|| format!("connect spot ledger {spot_addr}"))?;
        Ok(Self::new(option, spot, escrow_user, asset))
    }

    pub fn with_poll(mut self, poll: Duration) -> Self {
        self.poll = poll.max(Duration::from_millis(1));
        self
    }

    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = limit.clamp(1, 4096);
        self
    }

    pub fn with_reconcile_interval(mut self, interval: Duration) -> Self {
        self.reconcile_every = interval.max(Duration::from_millis(1));
        self
    }

    pub fn with_stuck_after(mut self, threshold: Duration) -> Self {
        self.stuck_after = threshold;
        self
    }

    pub fn stats(&self) -> BridgeWorkerStats {
        self.stats
    }

    pub fn asset(&self) -> AssetId {
        self.asset
    }

    pub fn escrow_user(&self) -> UserId {
        self.escrow_user
    }

    /// Processes at most one stage of every currently pending transfer.
    pub async fn tick(&mut self) {
        let transfers = match self.option.pending_bridge_transfers(self.limit).await {
            Ok(transfers) => transfers,
            Err(error) => {
                self.stats.failures += 1;
                warn!(%error, "bridge could not read pending transfers");
                return;
            }
        };
        for transfer in transfers {
            self.stats.steps += 1;
            match self.process_step(&transfer).await {
                Ok(BridgeState::Complete) => self.stats.completed += 1,
                Ok(_) => {}
                Err(StepError::Retry(reason)) => {
                    self.stats.failures += 1;
                    warn!(
                        transfer_id = transfer.transfer_id,
                        state = transfer.state.as_str(),
                        reason,
                        "bridge step will retry"
                    );
                }
                Err(StepError::Fatal(reason)) => {
                    self.stats.failed += 1;
                    warn!(
                        transfer_id = transfer.transfer_id,
                        state = transfer.state.as_str(),
                        reason,
                        "bridge transfer failed"
                    );
                    self.fail(transfer.transfer_id, &reason).await;
                }
            }
        }
    }

    async fn process_step(&mut self, transfer: &BridgeTransfer) -> Result<BridgeState, StepError> {
        match (transfer.direction, transfer.state) {
            (BridgeDirection::Deposit, BridgeState::Pending) => {
                // Fail fast when the spot user cannot fund the first leg; it
                // avoids leaving a permanent pending record for a bad request.
                let account = self.spot.account(transfer.user, transfer.asset).await?;
                if account.available < transfer.amount {
                    return Err(StepError::Fatal(format!(
                        "spot user {} has {} available but transfer needs {}",
                        transfer.user, account.available, transfer.amount
                    )));
                }
                self.spot_move(transfer.user, transfer, false).await?;
                self.advance(transfer.transfer_id, BridgeState::SpotSourceApplied)
                    .await
            }
            (BridgeDirection::Deposit, BridgeState::SpotSourceApplied) => {
                self.spot_move(self.escrow_user, transfer, true).await?;
                self.advance(transfer.transfer_id, BridgeState::SpotDestinationApplied)
                    .await
            }
            (BridgeDirection::Deposit, BridgeState::SpotDestinationApplied) => {
                self.options_move(transfer, true).await?;
                self.advance(transfer.transfer_id, BridgeState::Complete)
                    .await
            }
            (BridgeDirection::Withdraw, BridgeState::Pending) => {
                self.options_move(transfer, false).await?;
                self.advance(transfer.transfer_id, BridgeState::OptionsApplied)
                    .await
            }
            (BridgeDirection::Withdraw, BridgeState::OptionsApplied) => {
                let account = self.spot.account(self.escrow_user, transfer.asset).await?;
                if account.available < transfer.amount {
                    return Err(StepError::Fatal(format!(
                        "spot escrow {} has {} available but withdrawal needs {}",
                        self.escrow_user, account.available, transfer.amount
                    )));
                }
                self.spot_move(self.escrow_user, transfer, false).await?;
                self.advance(transfer.transfer_id, BridgeState::SpotSourceApplied)
                    .await
            }
            (BridgeDirection::Withdraw, BridgeState::SpotSourceApplied) => {
                self.spot_move(transfer.user, transfer, true).await?;
                self.advance(transfer.transfer_id, BridgeState::SpotDestinationApplied)
                    .await
            }
            (BridgeDirection::Withdraw, BridgeState::SpotDestinationApplied) => {
                self.advance(transfer.transfer_id, BridgeState::Complete)
                    .await
            }
            (_, BridgeState::Complete | BridgeState::Failed) => Ok(transfer.state),
            (_, state) => Err(StepError::Retry(format!(
                "unexpected bridge state {} for {}",
                state.as_str(),
                transfer.direction.as_str()
            ))),
        }
    }

    async fn spot_move(
        &mut self,
        user: UserId,
        transfer: &BridgeTransfer,
        deposit: bool,
    ) -> Result<(), StepError> {
        let command = if deposit {
            LedgerCommand::Deposit {
                user,
                asset: transfer.asset,
                amount: transfer.amount,
                external_ref: bridge_external_ref(transfer.transfer_id),
            }
        } else {
            LedgerCommand::Withdraw {
                user,
                asset: transfer.asset,
                amount: transfer.amount,
                external_ref: bridge_external_ref(transfer.transfer_id),
            }
        };
        let response = self.spot.submit(&command).await?;
        match response.outcome {
            LedgerOutcome::Applied { .. } => Ok(()),
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::DuplicateExternalRef,
            } => Ok(()),
            LedgerOutcome::Rejected { code } => Err(StepError::Fatal(format!(
                "spot {} for user {user} rejected with {}",
                if deposit { "deposit" } else { "withdraw" },
                code.as_str()
            ))),
            other => Err(StepError::Fatal(format!(
                "unexpected spot response for bridge transfer: {other:?}"
            ))),
        }
    }

    async fn options_move(
        &mut self,
        transfer: &BridgeTransfer,
        credit: bool,
    ) -> Result<(), StepError> {
        let response = if credit {
            self.option
                .credit_collateral(
                    transfer.transfer_id,
                    transfer.user,
                    transfer.asset,
                    transfer.amount,
                )
                .await?
        } else {
            self.option
                .debit_collateral(
                    transfer.transfer_id,
                    transfer.user,
                    transfer.asset,
                    transfer.amount,
                )
                .await?
        };
        match response.outcome {
            OptionOutcome::Applied { .. } => Ok(()),
            OptionOutcome::Rejected { code } => Err(StepError::Fatal(format!(
                "option {} for transfer {} rejected with {}",
                if credit { "credit" } else { "debit" },
                transfer.transfer_id,
                code.as_str()
            ))),
            other => Err(StepError::Fatal(format!(
                "unexpected option response for bridge transfer: {other:?}"
            ))),
        }
    }

    async fn advance(
        &mut self,
        transfer_id: TransferId,
        to: BridgeState,
    ) -> Result<BridgeState, StepError> {
        let response = self
            .option
            .advance_bridge_transfer(transfer_id, to, now_ms())
            .await?;
        match response.outcome {
            OptionOutcome::BridgeTransfer { state, .. } => Ok(state),
            OptionOutcome::Rejected { code } => Err(StepError::Retry(format!(
                "bridge advance {transfer_id} -> {} rejected with {}",
                to.as_str(),
                code.as_str()
            ))),
            other => Err(StepError::Retry(format!(
                "unexpected bridge advance response: {other:?}"
            ))),
        }
    }

    async fn fail(&mut self, transfer_id: TransferId, reason: &str) {
        let reason = truncate_reason(reason);
        if let Err(error) = self
            .option
            .fail_bridge_transfer(transfer_id, &reason, now_ms())
            .await
        {
            warn!(%error, transfer_id, "bridge could not record transfer failure");
        }
    }

    /// Reconciles the spot escrow against option user collateral, records the
    /// observation in the replicated table, and reports stuck transfers.
    pub async fn reconcile(&mut self) -> Result<BridgeReconcile> {
        let account = self
            .spot
            .account(self.escrow_user, self.asset)
            .await
            .context("read spot escrow account")?;
        let spot_escrow = account.available + account.held;
        let liability = self
            .option
            .bridge_liability(self.asset)
            .await
            .context("read option liability")?;
        let stats = self
            .option
            .bridge_stats()
            .await
            .context("read bridge stats")?;
        let pending = self
            .option
            .pending_bridge_transfers(self.limit.max(256))
            .await
            .context("read pending bridge transfers")?;
        let now = now_ms();
        let stuck_threshold = self.stuck_after.as_millis() as u64;
        let mut stuck = 0u64;
        for transfer in &pending {
            let age = now.saturating_sub(transfer.updated_ms);
            if age > stuck_threshold {
                stuck += 1;
                warn!(
                    transfer_id = transfer.transfer_id,
                    user = transfer.user,
                    direction = transfer.direction.as_str(),
                    state = transfer.state.as_str(),
                    age_ms = age,
                    "bridge transfer is stuck"
                );
            }
        }
        let backed = spot_escrow >= liability;
        let reason = format!(
            "spot escrow {spot_escrow} vs option liability {liability}; pending={} failed={} stuck={stuck}",
            stats.pending, stats.failed
        );
        let response = self
            .option
            .set_bridge_backing(
                self.asset,
                spot_escrow,
                liability,
                &truncate_reason(&reason),
                now,
            )
            .await
            .context("record bridge backing")?;
        match response.outcome {
            OptionOutcome::BridgeBacking {
                backed: recorded, ..
            } => {
                if recorded != backed {
                    return Err(anyhow!(
                        "option ledger recorded backed={recorded} but worker computed {backed}"
                    ));
                }
            }
            other => return Err(anyhow!("unexpected bridge backing response: {other:?}")),
        }
        self.stats.reconciliations += 1;
        self.stats.stuck = stuck;
        if !backed {
            warn!(
                asset = self.asset,
                %spot_escrow,
                %liability,
                "option collateral is under-backed; new risk is blocked"
            );
        } else {
            info!(
                asset = self.asset,
                %spot_escrow,
                %liability,
                pending = pending.len(),
                failed = stats.failed,
                "bridge reconciliation"
            );
        }
        Ok(BridgeReconcile {
            spot_escrow,
            liability,
            backed,
            pending: stats.pending,
            failed: stats.failed,
            stuck,
        })
    }

    pub async fn run_until<F>(&mut self, shutdown: F)
    where
        F: Future<Output = ()>,
    {
        tokio::pin!(shutdown);
        if let Err(error) = self.reconcile().await {
            self.stats.failures += 1;
            warn!(%error, "bridge initial reconciliation failed");
        }
        let mut next_reconcile = tokio::time::Instant::now() + self.reconcile_every;
        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                _ = sleep(self.poll) => {
                    self.tick().await;
                    if tokio::time::Instant::now() >= next_reconcile {
                        if let Err(error) = self.reconcile().await {
                            self.stats.failures += 1;
                            warn!(%error, "bridge reconciliation failed");
                        }
                        next_reconcile = tokio::time::Instant::now() + self.reconcile_every;
                    }
                }
            }
        }
    }
}

fn truncate_reason(reason: &str) -> String {
    reason.chars().take(MAX_REASON).collect()
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::truncate_reason;

    #[test]
    fn reason_is_bounded_by_characters() {
        let reason = "é".repeat(600);
        assert_eq!(truncate_reason(&reason).chars().count(), 512);
    }
}
