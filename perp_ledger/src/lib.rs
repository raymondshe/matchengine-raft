//! Matchengine perpetual ledger service.
//!
//! The perp ledger owns perp collateral (USDT), positions, positions margin,
//! perp order intents/outbox, funding/insurance state and mark checkpoints.
//! The funding producer and the mark-price liquidation/insurance/ADL workflow
//! live here too (#46f). It is a separate Raft group from the spot ledger
//! (wire v8 / snapshot v8) and the spot ledger is untouched.
//!
//! Implemented: instruments, collateral accounts/holds, idempotent bridge
//! credit/debit, perp intents + submit/cancel/amend outbox, ordered engine-event
//! apply with the isolated margin/PnL lifecycle, a long/short liquidation
//! index, price-weighted funding sweeps, insurance-pool registration/funding,
//! mark-price `StartLiquidation` with bankruptcy-price settlement and the
//! insurance/ADL/socialized-loss waterfall, mark checkpoints, the durable
//! collateral-bridge transfer table, snapshots and the gRPC/Raft harness.
//!
//! Mark rules: a live mark is an off-ledger risk observation. Normal
//! placements/fills carry no mark; only a future risk/trigger decision carries
//! the mark it used. `SetMarkCheckpoint` is an optional read/backstop record,
//! not a tick stream.

pub mod api;
pub mod bootstrap;
pub mod bridge;
pub mod client;
pub mod dispatch;
pub mod funding;
pub mod ingest;
pub mod liquidation;
pub mod mark;
pub mod network;
pub mod read_budget;
pub mod state;
pub mod status;
pub mod store;
pub mod submit;
pub mod types;
pub mod wire;

use openraft::BasicNode;

pub use crate::types::PerpCommand;
pub use crate::types::PerpOutcome;
pub use crate::types::PerpResponse;

openraft::declare_raft_types!(
    /// OpenRaft type configuration for the perpetual ledger.
    pub PerpTypeConfig:
        D = PerpCommand,
        R = PerpResponse,
        Node = BasicNode,
);

pub type PerpNodeId = u64;
pub type PerpRaft = openraft::Raft<PerpTypeConfig, crate::store::state_machine::PerpStateMachine>;
pub type PerpLogStore = matchengine_raft::store::LogStore<PerpTypeConfig>;

/// The shared Raft/API/store plumbing retains the `Ledger*` names internally.
/// These aliases keep the perp crate's public surface explicit while a later
/// mechanical rename removes the legacy names.
pub type LedgerTypeConfig = PerpTypeConfig;
pub type LedgerRaft = PerpRaft;
pub type LedgerLogStore = PerpLogStore;

pub use crate::state::PerpState;
pub use crate::store::state_machine::PerpStateMachine;
pub use crate::types::PerpCommand as Command;
pub use crate::types::PerpOutcome as Outcome;
pub use crate::types::PerpResponse as Response;

// Compatibility aliases used by the copied gRPC/API plumbing.
pub use crate::state::PerpState as LedgerState;
pub use crate::store::state_machine::PerpStateMachine as LedgerStateMachine;
pub use crate::types::PerpCommand as LedgerCommand;
pub use crate::types::PerpOutcome as LedgerOutcome;
pub use crate::types::PerpResponse as LedgerResponse;

/// Resolves on SIGINT or SIGTERM, so a perp binary running as PID 1 drains on
/// a Kubernetes roll instead of waiting for the 30 s grace period.
pub async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::SignalKind;
        use tokio::signal::unix::signal;

        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                }
            }
            Err(error) => {
                tracing::warn!(%error, "SIGTERM handler unavailable; waiting for SIGINT");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
