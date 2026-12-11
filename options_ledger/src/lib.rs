//! Matchengine options ledger service.
//!
//! The options ledger owns option collateral, signed positions, short margin,
//! premium accounting, option order intents/outbox, insurance pools and the
//! deterministic expiry-settlement record. It is a separate Raft group and
//! release train from the spot ledger; the spot ledger is
//! untouched.
//!
//! V1 scope: European, cash-settled contracts on one underlying per ledger
//! (QQQ/USD is the reference), a single-leg CLOB per contract, paid-in-full
//! long premium, stress-based short margin and automatic in-the-money cash
//! settlement. Pricing, implied volatility and the stress surface are computed
//! off-ledger; `apply` only consumes a replicated risk checkpoint and never
//! evaluates Black-Scholes.

pub mod api;
pub mod bootstrap;
pub mod bridge;
pub mod client;
pub mod dispatch;
pub mod expiry;
pub mod ingest;
pub mod network;
pub mod pricing;
pub mod risk;
pub mod risk_close;
pub mod state;
pub mod status;
pub mod store;
pub mod submit;
pub mod targets;
pub mod types;
pub mod wire;

use openraft::BasicNode;

pub use crate::types::OptionCommand;
pub use crate::types::OptionOutcome;
pub use crate::types::OptionResponse;

openraft::declare_raft_types!(
    /// OpenRaft type configuration for the options ledger.
    pub OptionTypeConfig:
        D = OptionCommand,
        R = OptionResponse,
        Node = BasicNode,
);

pub type OptionNodeId = u64;
pub type OptionRaft =
    openraft::Raft<OptionTypeConfig, crate::store::state_machine::OptionStateMachine>;
pub type OptionLogStore = matchengine_raft::store::LogStore<OptionTypeConfig>;

/// The shared Raft/API/store plumbing retains the `Ledger*` names internally.
/// These aliases keep the option crate's public surface explicit while a later
/// mechanical rename removes the legacy names.
pub type LedgerTypeConfig = OptionTypeConfig;
pub type LedgerRaft = OptionRaft;
pub type LedgerLogStore = OptionLogStore;

pub use crate::state::OptionState;
pub use crate::store::state_machine::OptionStateMachine;
pub use crate::types::OptionCommand as Command;
pub use crate::types::OptionOutcome as Outcome;
pub use crate::types::OptionResponse as Response;

// Compatibility aliases used by the copied gRPC/API plumbing.
pub use crate::state::OptionState as LedgerState;
pub use crate::store::state_machine::OptionStateMachine as LedgerStateMachine;
pub use crate::types::OptionCommand as LedgerCommand;
pub use crate::types::OptionOutcome as LedgerOutcome;
pub use crate::types::OptionResponse as LedgerResponse;

/// Resolves on SIGINT or SIGTERM, so an options binary running as PID 1 drains
/// on a Kubernetes roll instead of waiting for the 30 s grace period.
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
