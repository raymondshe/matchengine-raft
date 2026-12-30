//! Product-generic collateral-bridge worker.
//!
//! The bridge moves collateral between the spot ledger and a risk ledger
//! (perpetual, options or delivery). The spot side uses two commands:
//!
//! - spot -> escrow is `BridgeWithdraw(user)` followed by `Deposit(escrow_user)`;
//! - escrow -> spot is `BridgeWithdraw(escrow_user)` followed by `Deposit(user)`.
//!
//! Both spot commands are idempotent by `(kind, external_ref)`, and the risk
//! ledger credit/debit is idempotent by `transfer_id`. A durable transfer
//! table in the risk ledger records the stage, so a crash between any two
//! commands resumes without moving funds twice. The escrow account is a
//! reserved spot user id; the spot ledger's wire/snapshot version does not
//! change.
//!
//! The product keeps its own replicated `BridgeDirection`/`BridgeState`/
//! `BridgeTransfer` types (their postcard/JSON encodings are part of each
//! ledger's snapshot and read surface). This module owns the worker state
//! machine and talks to the product through [`BridgeProductClient`] and to
//! the spot ledger through [`SpotBridgeClient`].

use std::fmt;
use std::future::Future;
use std::ops::Add;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use async_trait::async_trait;
use serde::Serialize;
use tokio::time::sleep;
use tracing::info;
use tracing::warn;

use matchengine_service::Backoff;
use matchengine_service::FailureLog;
pub use matchengine_service::now_ms;

const MAX_REASON: usize = 512;
const WORKER_LOG_INTERVAL: Duration = Duration::from_secs(30);
const WORKER_RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(5);

/// Copyable amounts (the ledgers use the engine's exact fixed-point type).
pub trait BridgeAmount:
    Copy + PartialOrd + Add<Output = Self> + fmt::Display + Send + Sync + 'static
{
}

impl<T> BridgeAmount for T where
    T: Copy + PartialOrd + Add<Output = T> + fmt::Display + Send + Sync + 'static
{
}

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
pub struct BridgeReconcile<A> {
    pub spot_escrow: A,
    pub liability: A,
    pub backed: bool,
    pub pending: u64,
    pub failed: u64,
    pub stuck: u64,
}

/// Neutral view of the spot account balance needed by the bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BridgeSpotAccount<A> {
    pub available: A,
    pub held: A,
}

/// Result of one idempotent spot `Deposit`/`BridgeWithdraw` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpotMoveOutcome {
    Applied,
    /// The same `(kind, external_ref)` was already applied.
    Duplicate,
    /// The reference exists without a matching debit result. Keep the
    /// transfer pending for reconciliation instead of guessing the outcome.
    UnresolvedDebit,
    Rejected {
        code: String,
    },
    Unexpected {
        debug: String,
    },
}

/// Result of a product collateral credit/debit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollateralOutcome {
    Applied,
    Rejected { code: String },
    Unexpected { debug: String },
}

/// Result of advancing a product bridge-transfer record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdvanceOutcome<S> {
    Advanced { state: S },
    Rejected { code: String },
    Unexpected { debug: String },
}

/// Result of recording a reconciliation observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackingOutcome {
    Recorded { backed: bool },
    Unexpected { debug: String },
}

/// View of the product bridge counters used by reconciliation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BridgeStatsView {
    pub pending: u64,
    pub failed: u64,
}

/// Result of creating one durable bridge transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeBeginOutcome {
    pub seq: u64,
    pub rejected_code: Option<String>,
}

/// The product (perpetual or options) side of the bridge.
#[async_trait]
pub trait BridgeProductClient: Send + Sync + 'static {
    type Amount: BridgeAmount;
    type Transfer: Send + Sync + Serialize + 'static;
    type Direction: Copy + Send + Sync + 'static;
    type State: Copy + PartialEq + Eq + Send + Sync + 'static;
    type Error: std::error::Error + Send + Sync + 'static;

    /// Short product label used in worker errors and logs (`perp` / `option`).
    const PRODUCT: &'static str;
    /// Ledger label used in connection errors (`perp ledger` / `option ledger`).
    const LEDGER_LABEL: &'static str;

    fn transfer_id(transfer: &Self::Transfer) -> u128;
    fn transfer_user(transfer: &Self::Transfer) -> u64;
    fn transfer_asset(transfer: &Self::Transfer) -> u32;
    fn transfer_amount(transfer: &Self::Transfer) -> Self::Amount;
    fn transfer_direction(transfer: &Self::Transfer) -> Self::Direction;
    fn transfer_state(transfer: &Self::Transfer) -> Self::State;
    fn transfer_updated_ms(transfer: &Self::Transfer) -> u64;

    fn bridge_external_ref(transfer_id: u128) -> u128;

    fn is_deposit(direction: Self::Direction) -> bool;
    fn direction_label(direction: Self::Direction) -> &'static str;
    fn pending_state() -> Self::State;
    fn spot_source_applied_state() -> Self::State;
    fn spot_destination_applied_state() -> Self::State;
    fn product_applied_state() -> Self::State;
    fn complete_state() -> Self::State;
    fn is_terminal(state: Self::State) -> bool;
    fn state_label(state: Self::State) -> &'static str;

    async fn connect_product(addr: &str) -> Result<Self>
    where
        Self: Sized;

    async fn pending_bridge_transfers(
        &self,
        limit: usize,
    ) -> std::result::Result<Vec<Self::Transfer>, Self::Error>;

    async fn begin_bridge_transfer(
        &self,
        transfer_id: u128,
        user: u64,
        asset: u32,
        amount: Self::Amount,
        deposit: bool,
        now_ms: u64,
    ) -> std::result::Result<BridgeBeginOutcome, Self::Error>;

    async fn bridge_transfer(
        &self,
        transfer_id: u128,
    ) -> std::result::Result<Option<Self::Transfer>, Self::Error>;

    async fn bridge_transfers(
        &self,
        state: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Self::Transfer>, Self::Error>;

    async fn credit_collateral(
        &self,
        transfer_id: u128,
        user: u64,
        asset: u32,
        amount: Self::Amount,
    ) -> std::result::Result<CollateralOutcome, Self::Error>;

    async fn debit_collateral(
        &self,
        transfer_id: u128,
        user: u64,
        asset: u32,
        amount: Self::Amount,
    ) -> std::result::Result<CollateralOutcome, Self::Error>;

    async fn advance_bridge_transfer(
        &self,
        transfer_id: u128,
        to: Self::State,
        now_ms: u64,
    ) -> std::result::Result<AdvanceOutcome<Self::State>, Self::Error>;

    async fn fail_bridge_transfer(
        &self,
        transfer_id: u128,
        reason: &str,
        now_ms: u64,
    ) -> std::result::Result<(), Self::Error>;

    async fn bridge_liability(&self, asset: u32) -> std::result::Result<Self::Amount, Self::Error>;

    async fn bridge_stats(&self) -> std::result::Result<BridgeStatsView, Self::Error>;

    async fn set_bridge_backing(
        &self,
        asset: u32,
        spot_escrow: Self::Amount,
        liability: Self::Amount,
        reason: &str,
        now_ms: u64,
    ) -> std::result::Result<BackingOutcome, Self::Error>;
}

/// The spot-ledger side of the bridge, implemented once by `matchengine-ledger`
/// so all risk ledgers share the same `Deposit`/`BridgeWithdraw` mapping.
#[async_trait]
pub trait SpotBridgeClient<A: BridgeAmount>: Send + Sync + 'static {
    type Error: std::error::Error + Send + Sync + 'static;

    async fn connect_spot(addr: &str) -> Result<Self>
    where
        Self: Sized;

    async fn spot_account(
        &mut self,
        user: u64,
        asset: u32,
    ) -> std::result::Result<BridgeSpotAccount<A>, Self::Error>;

    async fn spot_move(
        &mut self,
        user: u64,
        asset: u32,
        amount: A,
        deposit: bool,
        external_ref: u128,
    ) -> std::result::Result<SpotMoveOutcome, Self::Error>;
}

/// A worker failure that must either be retried (transport/leader change) or
/// fail the transfer permanently (a spot/product business rejection).
#[derive(Debug)]
enum StepError {
    Retry(String),
    Fatal(String),
}

/// One bridge worker. Multiple workers are safe: every spot/product leg is
/// idempotent, and the transfer table only accepts the next legal state.
pub struct BridgeWorker<P, S>
where
    P: BridgeProductClient,
    S: SpotBridgeClient<P::Amount>,
{
    product: P,
    spot: S,
    escrow_user: u64,
    asset: u32,
    poll: Duration,
    limit: usize,
    reconcile_every: Duration,
    stuck_after: Duration,
    read_failures: FailureLog,
    step_failures: FailureLog,
    reconcile_failures: FailureLog,
    retry_backoff: Backoff,
    stats: BridgeWorkerStats,
}

impl<P, S> BridgeWorker<P, S>
where
    P: BridgeProductClient,
    S: SpotBridgeClient<P::Amount>,
{
    pub fn new(product: P, spot: S, escrow_user: u64, asset: u32) -> Self {
        Self {
            product,
            spot,
            escrow_user,
            asset,
            poll: Duration::from_millis(250),
            limit: 64,
            reconcile_every: Duration::from_secs(10),
            stuck_after: Duration::from_secs(60),
            read_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            step_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            reconcile_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            retry_backoff: Backoff::new(Duration::from_millis(250), WORKER_RECONNECT_BACKOFF_MAX),
            stats: BridgeWorkerStats::default(),
        }
    }

    pub async fn connect(
        product_addr: &str,
        spot_addr: &str,
        escrow_user: u64,
        asset: u32,
    ) -> Result<Self> {
        let product = P::connect_product(product_addr).await?;
        let spot = S::connect_spot(spot_addr).await?;
        Ok(Self::new(product, spot, escrow_user, asset))
    }

    pub fn with_poll(mut self, poll: Duration) -> Self {
        self.poll = poll.max(Duration::from_millis(1));
        self.retry_backoff = Backoff::new(
            self.poll.max(Duration::from_millis(25)),
            WORKER_RECONNECT_BACKOFF_MAX,
        );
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

    pub fn asset(&self) -> u32 {
        self.asset
    }

    pub fn escrow_user(&self) -> u64 {
        self.escrow_user
    }

    /// Processes at most one stage of every currently pending transfer.
    pub async fn tick(&mut self) {
        let transfers = match self.product.pending_bridge_transfers(self.limit).await {
            Ok(transfers) => {
                if let Some(recovered) = self.read_failures.succeed() {
                    info!(
                        attempts = recovered.attempts,
                        elapsed_ms = recovered.elapsed_ms,
                        suppressed = recovered.suppressed,
                        "{} bridge pending-transfer read recovered",
                        P::PRODUCT
                    );
                }
                transfers
            }
            Err(error) => {
                self.stats.failures += 1;
                if let Some(notice) = self.read_failures.fail() {
                    warn!(
                        %error,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "{} bridge could not read pending transfers; retrying",
                        P::PRODUCT
                    );
                }
                return;
            }
        };
        let mut retry_failed = false;
        for transfer in transfers {
            self.stats.steps += 1;
            match self.process_step(&transfer).await {
                Ok(state) if state == P::complete_state() => self.stats.completed += 1,
                Ok(_) => {}
                Err(StepError::Retry(reason)) => {
                    retry_failed = true;
                    self.stats.failures += 1;
                    if let Some(notice) = self.step_failures.fail() {
                        warn!(
                            transfer_id = P::transfer_id(&transfer),
                            state = P::state_label(P::transfer_state(&transfer)),
                            reason,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "{} bridge step will retry",
                            P::PRODUCT
                        );
                    }
                }
                Err(StepError::Fatal(reason)) => {
                    self.stats.failed += 1;
                    warn!(
                        transfer_id = P::transfer_id(&transfer),
                        state = P::state_label(P::transfer_state(&transfer)),
                        reason,
                        "bridge transfer failed"
                    );
                    self.fail(P::transfer_id(&transfer), &reason).await;
                }
            }
        }
        if !retry_failed {
            self.retry_backoff.reset();
            if let Some(recovered) = self.step_failures.succeed() {
                info!(
                    attempts = recovered.attempts,
                    elapsed_ms = recovered.elapsed_ms,
                    suppressed = recovered.suppressed,
                    "{} bridge step recovered",
                    P::PRODUCT
                );
            }
        }
    }

    async fn process_step(
        &mut self,
        transfer: &P::Transfer,
    ) -> std::result::Result<P::State, StepError> {
        let direction = P::transfer_direction(transfer);
        let state = P::transfer_state(transfer);
        if P::is_terminal(state) {
            return Ok(state);
        }
        if P::is_deposit(direction) {
            if state == P::pending_state() {
                // A lost acknowledgement leaves this phase pending even
                // after a full debit. Let spot replay its recorded decision.
                self.spot_move(P::transfer_user(transfer), transfer, false)
                    .await?;
                self.advance(P::transfer_id(transfer), P::spot_source_applied_state())
                    .await
            } else if state == P::spot_source_applied_state() {
                self.spot_move(self.escrow_user, transfer, true).await?;
                self.advance(
                    P::transfer_id(transfer),
                    P::spot_destination_applied_state(),
                )
                .await
            } else if state == P::spot_destination_applied_state() {
                self.product_move(transfer, true).await?;
                self.advance(P::transfer_id(transfer), P::complete_state())
                    .await
            } else {
                Err(Self::unexpected_state(direction, state))
            }
        } else if state == P::pending_state() {
            self.product_move(transfer, false).await?;
            self.advance(P::transfer_id(transfer), P::product_applied_state())
                .await
        } else if state == P::product_applied_state() {
            self.spot_move(self.escrow_user, transfer, false).await?;
            self.advance(P::transfer_id(transfer), P::spot_source_applied_state())
                .await
        } else if state == P::spot_source_applied_state() {
            self.spot_move(P::transfer_user(transfer), transfer, true)
                .await?;
            self.advance(
                P::transfer_id(transfer),
                P::spot_destination_applied_state(),
            )
            .await
        } else if state == P::spot_destination_applied_state() {
            self.advance(P::transfer_id(transfer), P::complete_state())
                .await
        } else {
            Err(Self::unexpected_state(direction, state))
        }
    }

    fn unexpected_state(direction: P::Direction, state: P::State) -> StepError {
        StepError::Retry(format!(
            "unexpected bridge state {} for {}",
            P::state_label(state),
            P::direction_label(direction)
        ))
    }

    async fn spot_move(
        &mut self,
        user: u64,
        transfer: &P::Transfer,
        deposit: bool,
    ) -> std::result::Result<(), StepError> {
        let external_ref = P::bridge_external_ref(P::transfer_id(transfer));
        let outcome = self
            .spot
            .spot_move(
                user,
                P::transfer_asset(transfer),
                P::transfer_amount(transfer),
                deposit,
                external_ref,
            )
            .await
            .map_err(|error| StepError::Retry(error.to_string()))?;
        match outcome {
            SpotMoveOutcome::Applied | SpotMoveOutcome::Duplicate => Ok(()),
            SpotMoveOutcome::UnresolvedDebit => Err(StepError::Retry(format!(
                "spot debit {external_ref} requires reconciliation"
            ))),
            SpotMoveOutcome::Rejected { code } => Err(StepError::Fatal(format!(
                "spot {} for user {user} rejected with {code}",
                if deposit { "deposit" } else { "withdraw" }
            ))),
            SpotMoveOutcome::Unexpected { debug } => Err(StepError::Fatal(format!(
                "unexpected spot response for bridge transfer: {debug}"
            ))),
        }
    }

    async fn product_move(
        &mut self,
        transfer: &P::Transfer,
        credit: bool,
    ) -> std::result::Result<(), StepError> {
        let evidence = if credit {
            self.product
                .credit_collateral(
                    P::transfer_id(transfer),
                    P::transfer_user(transfer),
                    P::transfer_asset(transfer),
                    P::transfer_amount(transfer),
                )
                .await
        } else {
            self.product
                .debit_collateral(
                    P::transfer_id(transfer),
                    P::transfer_user(transfer),
                    P::transfer_asset(transfer),
                    P::transfer_amount(transfer),
                )
                .await
        };
        let outcome = evidence.map_err(|error| StepError::Retry(error.to_string()))?;
        match outcome {
            CollateralOutcome::Applied => Ok(()),
            CollateralOutcome::Rejected { code } => Err(StepError::Fatal(format!(
                "{} {} for transfer {} rejected with {code}",
                P::PRODUCT,
                if credit { "credit" } else { "debit" },
                P::transfer_id(transfer)
            ))),
            CollateralOutcome::Unexpected { debug } => Err(StepError::Fatal(format!(
                "unexpected {} response for bridge transfer: {debug}",
                P::PRODUCT
            ))),
        }
    }

    async fn advance(
        &mut self,
        transfer_id: u128,
        to: P::State,
    ) -> std::result::Result<P::State, StepError> {
        let outcome = self
            .product
            .advance_bridge_transfer(transfer_id, to, now_ms())
            .await
            .map_err(|error| StepError::Retry(error.to_string()))?;
        match outcome {
            AdvanceOutcome::Advanced { state } => Ok(state),
            AdvanceOutcome::Rejected { code } => Err(StepError::Retry(format!(
                "bridge advance {transfer_id} -> {} rejected with {code}",
                P::state_label(to)
            ))),
            AdvanceOutcome::Unexpected { debug } => Err(StepError::Retry(format!(
                "unexpected bridge advance response: {debug}"
            ))),
        }
    }

    async fn fail(&mut self, transfer_id: u128, reason: &str) {
        let reason = truncate_reason(reason);
        if let Err(error) = self
            .product
            .fail_bridge_transfer(transfer_id, &reason, now_ms())
            .await
        {
            warn!(%error, transfer_id, "bridge could not record transfer failure");
        }
    }

    /// Reconciles the spot escrow against product user collateral, records the
    /// observation in the replicated table, and reports stuck transfers.
    pub async fn reconcile(&mut self) -> Result<BridgeReconcile<P::Amount>> {
        let account = self
            .spot
            .spot_account(self.escrow_user, self.asset)
            .await
            .context("read spot escrow account")?;
        let spot_escrow = account.available + account.held;
        let liability = self
            .product
            .bridge_liability(self.asset)
            .await
            .with_context(|| format!("read {} liability", P::PRODUCT))?;
        let stats = self
            .product
            .bridge_stats()
            .await
            .context("read bridge stats")?;
        let pending = self
            .product
            .pending_bridge_transfers(self.limit.max(256))
            .await
            .context("read pending bridge transfers")?;
        let now = now_ms();
        let stuck_threshold = self.stuck_after.as_millis() as u64;
        let mut stuck = 0u64;
        for transfer in &pending {
            let age = now.saturating_sub(P::transfer_updated_ms(transfer));
            if age > stuck_threshold {
                stuck += 1;
                warn!(
                    transfer_id = P::transfer_id(transfer),
                    user = P::transfer_user(transfer),
                    direction = P::direction_label(P::transfer_direction(transfer)),
                    state = P::state_label(P::transfer_state(transfer)),
                    age_ms = age,
                    "bridge transfer is stuck"
                );
            }
        }
        let backed = spot_escrow >= liability;
        let reason = format!(
            "spot escrow {spot_escrow} vs {} liability {liability}; pending={} failed={} stuck={stuck}",
            P::PRODUCT,
            stats.pending,
            stats.failed
        );
        let response = self
            .product
            .set_bridge_backing(
                self.asset,
                spot_escrow,
                liability,
                &truncate_reason(&reason),
                now,
            )
            .await
            .context("record bridge backing")?;
        match response {
            BackingOutcome::Recorded { backed: recorded } => {
                if recorded != backed {
                    return Err(anyhow!(
                        "{} ledger recorded backed={recorded} but worker computed {backed}",
                        P::PRODUCT
                    ));
                }
            }
            BackingOutcome::Unexpected { debug } => {
                return Err(anyhow!("unexpected bridge backing response: {debug}"));
            }
        }
        self.stats.reconciliations += 1;
        self.stats.stuck = stuck;
        if !backed {
            warn!(
                asset = self.asset,
                %spot_escrow,
                %liability,
                "{} collateral is under-backed; new risk is blocked",
                P::PRODUCT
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
            if let Some(notice) = self.reconcile_failures.fail() {
                warn!(
                    error = %error_chain(&error),
                    attempts = notice.attempts,
                    elapsed_ms = notice.elapsed_ms,
                    suppressed = notice.suppressed,
                    "bridge initial reconciliation failed; retrying"
                );
            }
        }
        let mut next_reconcile = tokio::time::Instant::now() + self.reconcile_every;
        loop {
            let delay = if self.read_failures.is_failing() || self.step_failures.is_failing() {
                self.retry_backoff.next_delay()
            } else {
                self.poll
            };
            tokio::select! {
                _ = &mut shutdown => break,
                _ = sleep(delay) => {
                    self.tick().await;
                    if tokio::time::Instant::now() >= next_reconcile {
                        match self.reconcile().await {
                            Ok(_) => {
                                if let Some(recovered) = self.reconcile_failures.succeed() {
                                    info!(
                                        attempts = recovered.attempts,
                                        elapsed_ms = recovered.elapsed_ms,
                                        suppressed = recovered.suppressed,
                                        "bridge reconciliation recovered"
                                    );
                                }
                            }
                            Err(error) => {
                                self.stats.failures += 1;
                                if let Some(notice) = self.reconcile_failures.fail() {
                                    warn!(
                                        error = %error_chain(&error),
                                        attempts = notice.attempts,
                                        elapsed_ms = notice.elapsed_ms,
                                        suppressed = notice.suppressed,
                                        "bridge reconciliation failed; retrying"
                                    );
                                }
                            }
                        }
                        next_reconcile = tokio::time::Instant::now() + self.reconcile_every;
                    }
                }
            }
        }
    }
}

fn error_chain(error: &anyhow::Error) -> String {
    format!("{error:#}")
}

fn truncate_reason(reason: &str) -> String {
    reason.chars().take(MAX_REASON).collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::Mutex;

    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
    struct Amount(u64);

    impl std::fmt::Display for Amount {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}", self.0)
        }
    }

    impl std::ops::Add for Amount {
        type Output = Self;
        fn add(self, rhs: Self) -> Self::Output {
            Self(self.0 + rhs.0)
        }
    }

    impl PartialOrd for Amount {
        fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
            self.0.partial_cmp(&other.0)
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
    enum Dir {
        Deposit,
        Withdraw,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
    enum St {
        Pending,
        SpotSource,
        SpotDestination,
        ProductApplied,
        Complete,
        Failed,
    }

    #[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
    struct Transfer {
        id: u128,
        user: u64,
        asset: u32,
        amount: Amount,
        direction: Dir,
        state: St,
        updated_ms: u64,
    }

    #[derive(Debug)]
    struct TestError;

    impl std::fmt::Display for TestError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "test error")
        }
    }

    impl std::error::Error for TestError {}

    #[derive(Default)]
    struct ProductLog {
        calls: Vec<String>,
        pending: Vec<Transfer>,
        reject_credit: bool,
        backing: Option<(u64, u64)>,
    }

    struct FakeProduct {
        log: Arc<Mutex<ProductLog>>,
    }

    #[async_trait]
    impl BridgeProductClient for FakeProduct {
        type Amount = Amount;
        type Transfer = Transfer;
        type Direction = Dir;
        type State = St;
        type Error = TestError;

        const PRODUCT: &'static str = "perp";
        const LEDGER_LABEL: &'static str = "perp ledger";

        fn transfer_id(transfer: &Self::Transfer) -> u128 {
            transfer.id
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
            1 << 127 | transfer_id
        }
        fn is_deposit(direction: Self::Direction) -> bool {
            direction == Dir::Deposit
        }
        fn direction_label(direction: Self::Direction) -> &'static str {
            match direction {
                Dir::Deposit => "deposit",
                Dir::Withdraw => "withdraw",
            }
        }
        fn pending_state() -> Self::State {
            St::Pending
        }
        fn spot_source_applied_state() -> Self::State {
            St::SpotSource
        }
        fn spot_destination_applied_state() -> Self::State {
            St::SpotDestination
        }
        fn product_applied_state() -> Self::State {
            St::ProductApplied
        }
        fn complete_state() -> Self::State {
            St::Complete
        }
        fn is_terminal(state: Self::State) -> bool {
            matches!(state, St::Complete | St::Failed)
        }
        fn state_label(state: Self::State) -> &'static str {
            match state {
                St::Pending => "pending",
                St::SpotSource => "spot_source_applied",
                St::SpotDestination => "spot_destination_applied",
                St::ProductApplied => "perp_applied",
                St::Complete => "complete",
                St::Failed => "failed",
            }
        }

        async fn connect_product(_addr: &str) -> Result<Self> {
            Ok(Self {
                log: Arc::new(Mutex::new(ProductLog::default())),
            })
        }

        async fn pending_bridge_transfers(
            &self,
            _limit: usize,
        ) -> std::result::Result<Vec<Self::Transfer>, Self::Error> {
            Ok(self.log.lock().unwrap().pending.clone())
        }

        async fn begin_bridge_transfer(
            &self,
            transfer_id: u128,
            user: u64,
            asset: u32,
            amount: Self::Amount,
            deposit: bool,
            _now_ms: u64,
        ) -> std::result::Result<BridgeBeginOutcome, Self::Error> {
            self.log.lock().unwrap().pending.push(transfer(
                transfer_id,
                if deposit { Dir::Deposit } else { Dir::Withdraw },
                St::Pending,
            ));
            let _ = (user, asset, amount);
            Ok(BridgeBeginOutcome {
                seq: 1,
                rejected_code: None,
            })
        }

        async fn bridge_transfer(
            &self,
            transfer_id: u128,
        ) -> std::result::Result<Option<Self::Transfer>, Self::Error> {
            Ok(self
                .log
                .lock()
                .unwrap()
                .pending
                .iter()
                .find(|transfer| transfer.id == transfer_id)
                .cloned())
        }

        async fn bridge_transfers(
            &self,
            _state: &str,
            _limit: usize,
        ) -> std::result::Result<Vec<Self::Transfer>, Self::Error> {
            Ok(self.log.lock().unwrap().pending.clone())
        }

        async fn credit_collateral(
            &self,
            transfer_id: u128,
            _user: u64,
            _asset: u32,
            _amount: Self::Amount,
        ) -> std::result::Result<CollateralOutcome, Self::Error> {
            let mut log = self.log.lock().unwrap();
            log.calls.push(format!("credit:{transfer_id}"));
            if log.reject_credit {
                Ok(CollateralOutcome::Rejected {
                    code: "insufficient".to_string(),
                })
            } else {
                Ok(CollateralOutcome::Applied)
            }
        }

        async fn debit_collateral(
            &self,
            transfer_id: u128,
            _user: u64,
            _asset: u32,
            _amount: Self::Amount,
        ) -> std::result::Result<CollateralOutcome, Self::Error> {
            self.log
                .lock()
                .unwrap()
                .calls
                .push(format!("debit:{transfer_id}"));
            Ok(CollateralOutcome::Applied)
        }

        async fn advance_bridge_transfer(
            &self,
            transfer_id: u128,
            to: Self::State,
            _now_ms: u64,
        ) -> std::result::Result<AdvanceOutcome<Self::State>, Self::Error> {
            let mut log = self.log.lock().unwrap();
            log.calls
                .push(format!("advance:{transfer_id}:{}", Self::state_label(to)));
            for transfer in &mut log.pending {
                if transfer.id == transfer_id {
                    transfer.state = to;
                }
            }
            Ok(AdvanceOutcome::Advanced { state: to })
        }

        async fn fail_bridge_transfer(
            &self,
            transfer_id: u128,
            reason: &str,
            _now_ms: u64,
        ) -> std::result::Result<(), Self::Error> {
            let mut log = self.log.lock().unwrap();
            log.calls.push(format!("fail:{transfer_id}:{reason}"));
            for transfer in &mut log.pending {
                if transfer.id == transfer_id {
                    transfer.state = St::Failed;
                }
            }
            Ok(())
        }

        async fn bridge_liability(
            &self,
            _asset: u32,
        ) -> std::result::Result<Self::Amount, Self::Error> {
            Ok(Amount(0))
        }

        async fn bridge_stats(&self) -> std::result::Result<BridgeStatsView, Self::Error> {
            let pending = self.log.lock().unwrap().pending.len() as u64;
            Ok(BridgeStatsView { pending, failed: 0 })
        }

        async fn set_bridge_backing(
            &self,
            _asset: u32,
            spot_escrow: Self::Amount,
            liability: Self::Amount,
            _reason: &str,
            _now_ms: u64,
        ) -> std::result::Result<BackingOutcome, Self::Error> {
            let backed = spot_escrow >= liability;
            self.log.lock().unwrap().backing = Some((spot_escrow.0, liability.0));
            Ok(BackingOutcome::Recorded { backed })
        }
    }

    #[derive(Default)]
    struct SpotLog {
        calls: Vec<String>,
        available: u64,
        debit_result: Option<SpotMoveOutcome>,
    }

    struct FakeSpot {
        log: Arc<Mutex<SpotLog>>,
    }

    #[async_trait]
    impl SpotBridgeClient<Amount> for FakeSpot {
        type Error = TestError;

        async fn connect_spot(_addr: &str) -> Result<Self> {
            Ok(Self {
                log: Arc::new(Mutex::new(SpotLog::default())),
            })
        }

        async fn spot_account(
            &mut self,
            _user: u64,
            _asset: u32,
        ) -> std::result::Result<BridgeSpotAccount<Amount>, Self::Error> {
            Ok(BridgeSpotAccount {
                available: Amount(self.log.lock().unwrap().available),
                held: Amount(0),
            })
        }

        async fn spot_move(
            &mut self,
            user: u64,
            _asset: u32,
            amount: Amount,
            deposit: bool,
            external_ref: u128,
        ) -> std::result::Result<SpotMoveOutcome, Self::Error> {
            self.log.lock().unwrap().calls.push(format!(
                "{}:{user}:{}:{}",
                if deposit { "deposit" } else { "withdraw" },
                amount.0,
                external_ref
            ));
            if !deposit && let Some(outcome) = self.log.lock().unwrap().debit_result.take() {
                return Ok(outcome);
            }
            Ok(SpotMoveOutcome::Applied)
        }
    }

    fn transfer(id: u128, direction: Dir, state: St) -> Transfer {
        Transfer {
            id,
            user: 7,
            asset: 2,
            amount: Amount(100),
            direction,
            state,
            updated_ms: 1_000,
        }
    }

    type TestWorker = BridgeWorker<FakeProduct, FakeSpot>;
    type TestProductLog = Arc<Mutex<ProductLog>>;
    type TestSpotLog = Arc<Mutex<SpotLog>>;

    fn worker() -> (TestWorker, TestProductLog, TestSpotLog) {
        let product_log = Arc::new(Mutex::new(ProductLog::default()));
        let spot_log = Arc::new(Mutex::new(SpotLog {
            calls: Vec::new(),
            available: 1_000,
            debit_result: None,
        }));
        let worker = BridgeWorker::new(
            FakeProduct {
                log: product_log.clone(),
            },
            FakeSpot {
                log: spot_log.clone(),
            },
            9_000_007,
            2,
        );
        (worker, product_log, spot_log)
    }

    #[tokio::test]
    async fn deposit_walks_spot_then_product_stages() {
        let (mut worker, product_log, spot_log) = worker();
        product_log
            .lock()
            .unwrap()
            .pending
            .push(transfer(1, Dir::Deposit, St::Pending));
        for expected in [St::SpotSource, St::SpotDestination, St::Complete] {
            worker.tick().await;
            assert_eq!(product_log.lock().unwrap().pending[0].state, expected);
        }
        assert_eq!(worker.stats().steps, 3);
        assert_eq!(worker.stats().completed, 1);
        assert_eq!(
            spot_log.lock().unwrap().calls,
            vec![
                "withdraw:7:100:170141183460469231731687303715884105729",
                "deposit:9000007:100:170141183460469231731687303715884105729",
            ]
        );
        assert_eq!(
            product_log.lock().unwrap().calls,
            vec![
                "advance:1:spot_source_applied",
                "advance:1:spot_destination_applied",
                "credit:1",
                "advance:1:complete",
            ]
        );
    }

    #[tokio::test]
    async fn withdraw_walks_product_then_spot_stages() {
        let (mut worker, product_log, _spot_log) = worker();
        product_log
            .lock()
            .unwrap()
            .pending
            .push(transfer(2, Dir::Withdraw, St::Pending));
        for expected in [
            St::ProductApplied,
            St::SpotSource,
            St::SpotDestination,
            St::Complete,
        ] {
            worker.tick().await;
            assert_eq!(product_log.lock().unwrap().pending[0].state, expected);
        }
        assert_eq!(worker.stats().completed, 1);
        assert!(
            product_log
                .lock()
                .unwrap()
                .calls
                .iter()
                .any(|call| call == "debit:2")
        );
    }

    #[tokio::test]
    async fn terminal_transfers_are_ignored() {
        let (mut worker, product_log, _spot_log) = worker();
        product_log
            .lock()
            .unwrap()
            .pending
            .push(transfer(3, Dir::Deposit, St::Complete));
        product_log
            .lock()
            .unwrap()
            .pending
            .push(transfer(4, Dir::Withdraw, St::Failed));
        worker.tick().await;
        assert_eq!(worker.stats().steps, 2);
        assert_eq!(worker.stats().completed, 1);
        assert_eq!(worker.stats().failed, 0);
        assert!(product_log.lock().unwrap().calls.is_empty());
    }

    #[tokio::test]
    async fn product_rejection_fails_the_transfer_permanently() {
        let (mut worker, product_log, _spot_log) = worker();
        product_log.lock().unwrap().reject_credit = true;
        product_log
            .lock()
            .unwrap()
            .pending
            .push(transfer(5, Dir::Deposit, St::SpotDestination));
        worker.tick().await;
        let log = product_log.lock().unwrap();
        assert_eq!(worker.stats().failed, 1);
        assert_eq!(log.pending[0].state, St::Failed);
        assert!(log.calls.iter().any(|call| call.starts_with("fail:5:")));
    }

    #[tokio::test]
    async fn confirmed_insufficient_funds_fails_without_credit() {
        let (mut worker, product_log, spot_log) = worker();
        spot_log.lock().unwrap().debit_result = Some(SpotMoveOutcome::Rejected {
            code: "insufficient_funds".to_string(),
        });
        product_log
            .lock()
            .unwrap()
            .pending
            .push(transfer(6, Dir::Deposit, St::Pending));
        worker.tick().await;
        assert_eq!(worker.stats().failed, 1);
        assert_eq!(spot_log.lock().unwrap().calls.len(), 1);
        assert_eq!(product_log.lock().unwrap().pending[0].state, St::Failed);
    }

    #[tokio::test]
    async fn unresolved_debit_stays_pending_for_reconciliation() {
        let (mut worker, product_log, spot_log) = worker();
        spot_log.lock().unwrap().debit_result = Some(SpotMoveOutcome::UnresolvedDebit);
        product_log
            .lock()
            .unwrap()
            .pending
            .push(transfer(7, Dir::Deposit, St::Pending));
        worker.tick().await;
        let log = product_log.lock().unwrap();
        assert_eq!(log.pending[0].state, St::Pending);
        assert!(log.calls.is_empty());
        assert_eq!(worker.stats().failures, 1);
    }

    #[test]
    fn reason_is_bounded_by_characters() {
        let reason = "é".repeat(600);
        assert_eq!(truncate_reason(&reason).chars().count(), 512);
    }

    #[test]
    fn error_chain_keeps_the_underlying_cause() {
        let error = Err::<(), _>(TestError)
            .context("read spot escrow account")
            .context("bridge reconciliation")
            .unwrap_err();
        let rendered = error_chain(&error);
        assert!(rendered.contains("bridge reconciliation"), "{rendered}");
        assert!(rendered.contains("read spot escrow account"), "{rendered}");
        assert!(rendered.contains("test error"), "{rendered}");
    }
}
