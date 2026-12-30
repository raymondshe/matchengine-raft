//! Pure deterministic grid trading state machine shared by the spot, perpetual and delivery ledgers.
//!
//! This crate contains no I/O, no clock, no RNG and no wire/snapshot schema. Product adapters
//! supply normalized [`types::ProductRules`] and authoritative [`types::StrategySnapshot`] values
//! and translate the returned [`types::Effect`] list into their own ledger commands, holds and
//! outbox records.

pub mod fixed;
pub mod keys;
pub mod levels;
pub mod machine;
pub mod types;

pub use fixed::{DECIMALS, Fixed, SCALE};
pub use types::{GRID_SEMANTICS_VERSION, GridError};
