//! Durable delivery-ledger storage.

pub mod state_machine;

pub use state_machine::DeliveryStateMachine;
pub use state_machine::StoredSnapshot;
