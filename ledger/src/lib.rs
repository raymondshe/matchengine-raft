//! Matchengine ledger service: an in-memory, double-entry asset ledger
//! replicated by OpenRaft.
//!
//! This first slice implements the replicated state machine and a one-node
//! Raft harness. The HTTP API, engine ingestion, dispatcher and PostgreSQL
//! projector are added in later slices.

pub mod api;
pub mod client;
pub mod network;
pub mod state;
pub mod store;
pub mod types;
pub mod wire;

use openraft::BasicNode;

pub use crate::types::LedgerCommand;
use crate::types::LedgerResponse;

openraft::declare_raft_types!(
    /// OpenRaft type configuration for the ledger.
    pub LedgerTypeConfig:
        D = LedgerCommand,
        R = LedgerResponse,
        Node = BasicNode,
);

pub type LedgerNodeId = u64;
pub type LedgerRaft =
    openraft::Raft<LedgerTypeConfig, crate::store::state_machine::LedgerStateMachine>;
pub type LedgerLogStore = matchengine_raft::store::LogStore<LedgerTypeConfig>;

pub use crate::state::LedgerState;
pub use crate::store::state_machine::LedgerStateMachine;
pub use crate::types::LedgerCommand as Command;
pub use crate::types::LedgerOutcome as Outcome;
pub use crate::types::LedgerResponse as Response;
