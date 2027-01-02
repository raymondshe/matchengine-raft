//! Matchengine ledger service: an in-memory, double-entry asset ledger
//! replicated by OpenRaft.
//!
//! The implemented slice covers the replicated state machine, order intents,
//! holds, an in-ledger outbox, fill/batch settlement, engine event ingestion,
//! snapshots, the gRPC API/Raft harness and the outbox recovery dispatcher.
//! The dispatcher uses a leader-only advisory claim/lease; a separate clearing
//! policy service and the PostgreSQL projector are added in later slices.

pub mod api;
pub mod archive;
pub mod bridge;
pub mod client;
mod console;
pub mod dispatch;
pub mod grid;
pub mod grid_observer;
pub mod ingest;
pub mod ingest_status;
pub mod lease;
pub mod network;
pub mod projection;
pub mod projector;
mod projector_batch;
pub mod reconcile;
pub mod state;
pub mod status;
pub mod store;
pub mod submit;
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
