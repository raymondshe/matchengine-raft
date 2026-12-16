//! Concurrent submit coalescing and WAL group commit.
//!
//! The coalescer and group-commit worker live in `matchengine-ledger-kit`
//! (`matchengine_ledger_kit::submit`). This module binds the spot ledger's
//! command/response types to that generic worker and keeps the established
//! `matchengine_ledger::submit` public surface.

use matchengine_ledger_kit::submit::SubmitCommand;
use matchengine_ledger_kit::submit::SubmitResponse;

use crate::types::LedgerCommand;
use crate::types::LedgerResponse;

pub use matchengine_ledger_kit::submit::DEFAULT_ENTRIES_PER_WRITE;
pub use matchengine_ledger_kit::submit::MAX_BATCH_COMMANDS;
pub use matchengine_ledger_kit::submit::MAX_BATCH_WEIGHT;
pub use matchengine_ledger_kit::submit::SUBMIT_BATCHES;
pub use matchengine_ledger_kit::submit::SUBMIT_COMMANDS;
pub use matchengine_ledger_kit::submit::SUBMIT_MAX_ENTRIES;
pub use matchengine_ledger_kit::submit::SUBMIT_MAX_WRITE_COMMANDS;
pub use matchengine_ledger_kit::submit::SUBMIT_WRITES;
pub use matchengine_ledger_kit::submit::command_weight;

/// Handle used by the gRPC API to queue a write behind the coalescer.
pub type SubmitBatcher =
    matchengine_ledger_kit::submit::SubmitBatcher<LedgerCommand, LedgerResponse>;

impl SubmitCommand for LedgerCommand {
    fn batch(commands: Vec<Self>) -> Self {
        LedgerCommand::Batch { commands }
    }

    fn sub_commands(&self) -> Option<&[Self]> {
        match self {
            LedgerCommand::Batch { commands } => Some(commands),
            _ => None,
        }
    }

    fn leaf_weight(&self) -> usize {
        match self {
            LedgerCommand::ApplyEngineEvents { events, .. } => events.len(),
            LedgerCommand::SettleBatch { fills, .. } => fills.len(),
            _ => 1,
        }
    }
}

impl SubmitResponse for LedgerResponse {
    fn into_batch(self) -> Vec<Self> {
        self.batch
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::LedgerOutcome;
    use matchengine_raft::order_book::Fixed;

    fn deposit(external_ref: u128) -> LedgerCommand {
        LedgerCommand::Deposit {
            user: 1,
            asset: 1,
            amount: Fixed::from_units(1),
            external_ref,
        }
    }

    #[test]
    fn weights_isolate_bulk_pages() {
        let deposit = deposit(1);
        assert_eq!(command_weight(&deposit), 1);

        let events = LedgerCommand::ApplyEngineEvents {
            target: 1,
            engine_id: 1,
            events: Vec::new(),
        };
        assert_eq!(command_weight(&events), 1);

        let batch = LedgerCommand::Batch {
            commands: vec![deposit.clone(), deposit],
        };
        assert_eq!(command_weight(&batch), 2);

        // The response enum keeps the new variant constructible.
        let response = LedgerResponse {
            seq: 1,
            outcome: LedgerOutcome::Batch { applied: 0 },
            records: Vec::new(),
            batch: Vec::new(),
        };
        assert!(response.is_ok());
    }

    #[test]
    fn batch_response_splits_per_command_replies() {
        let response = LedgerResponse {
            seq: 3,
            outcome: LedgerOutcome::Batch { applied: 1 },
            records: Vec::new(),
            batch: vec![
                LedgerResponse {
                    seq: 2,
                    outcome: LedgerOutcome::Batch { applied: 0 },
                    records: Vec::new(),
                    batch: Vec::new(),
                },
                LedgerResponse {
                    seq: 3,
                    outcome: LedgerOutcome::Batch { applied: 0 },
                    records: Vec::new(),
                    batch: Vec::new(),
                },
            ],
        };
        assert_eq!(response.into_batch().len(), 2);
    }
}
