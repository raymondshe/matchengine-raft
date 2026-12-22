//! Matchengine delivery-futures ledger service.
//!
//! The delivery ledger owns base-coin collateral, inverse contract positions,
//! isolated margin/risk, order intents/outbox, contract lifecycle/settlement and
//! mark checkpoints. There is no funding state. It is a separate Raft group
//! (wire v1 / snapshot v1, `MRDLVSNAP`) from spot, perpetual and options.
//!
//! The crate implements the ledger core and off-ledger workers: contract
//! specs/status, inverse math, collateral accounts/holds, idempotent bridge
//! credit/debit, delivery intents and submit/cancel/amend outbox, ordered
//! engine-event apply with inverse margin/PnL, liquidation/ADL/insurance,
//! paged expiry settlement, mark/expiry workers, snapshots and the
//! gRPC/Raft harness.

pub mod api;
pub mod bootstrap;
pub mod bridge;
pub mod client;
pub mod dispatch;
pub mod expiry;
pub mod ingest;
pub mod liquidation;
pub mod mark;
pub mod math;
pub mod network;
pub mod read_budget;
pub mod state;
pub mod status;
pub mod store;
pub mod submit;
pub mod types;
pub mod wire;

use openraft::BasicNode;

pub use crate::types::DeliveryCommand;
pub use crate::types::DeliveryOutcome;
pub use crate::types::DeliveryResponse;

openraft::declare_raft_types!(
    /// OpenRaft type configuration for the delivery ledger.
    pub DeliveryTypeConfig:
        D = DeliveryCommand,
        R = DeliveryResponse,
        Node = BasicNode,
);

pub type DeliveryNodeId = u64;
pub type DeliveryRaft =
    openraft::Raft<DeliveryTypeConfig, crate::store::state_machine::DeliveryStateMachine>;
pub type DeliveryLogStore = matchengine_raft::store::LogStore<DeliveryTypeConfig>;

/// The shared Raft/API/store plumbing retains the `Ledger*` names internally.
/// These aliases keep the delivery crate's public surface explicit while a later
/// mechanical rename removes the legacy names.
pub type LedgerTypeConfig = DeliveryTypeConfig;
pub type LedgerRaft = DeliveryRaft;
pub type LedgerLogStore = DeliveryLogStore;

pub use crate::state::DeliveryState;
pub use crate::store::state_machine::DeliveryStateMachine;
pub use crate::types::DeliveryCommand as Command;
pub use crate::types::DeliveryOutcome as Outcome;
pub use crate::types::DeliveryResponse as Response;

// Compatibility aliases used by the copied gRPC/API plumbing.
pub use crate::state::DeliveryState as LedgerState;
pub use crate::store::state_machine::DeliveryStateMachine as LedgerStateMachine;
pub use crate::types::DeliveryCommand as LedgerCommand;
pub use crate::types::DeliveryOutcome as LedgerOutcome;
pub use crate::types::DeliveryResponse as LedgerResponse;

/// Resolves on SIGINT or SIGTERM, so a binary running as PID 1 drains on
/// a Kubernetes roll instead of waiting for the 30 s grace period.
pub use matchengine_service::shutdown_signal;
