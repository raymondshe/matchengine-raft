//! Durable ledger storage.

pub mod state_machine;

pub use state_machine::LedgerStateMachine;
pub use state_machine::StoredSnapshot;
