//! Concurrent submit coalescing and WAL group commit.
//!
//! The coalescer and group-commit worker live in `matchengine-ledger-kit`
//! (`matchengine_ledger_kit::submit`). This module binds the options ledger's
//! command/response types to that generic worker and keeps the established
//! `matchengine_options_ledger::submit` public surface.

use matchengine_ledger_kit::submit::SubmitCommand;
use matchengine_ledger_kit::submit::SubmitResponse;

use crate::types::OptionCommand;
use crate::types::OptionResponse;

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
    matchengine_ledger_kit::submit::SubmitBatcher<OptionCommand, OptionResponse>;

impl SubmitCommand for OptionCommand {
    fn batch(commands: Vec<Self>) -> Self {
        OptionCommand::Batch { commands }
    }

    fn sub_commands(&self) -> Option<&[Self]> {
        match self {
            OptionCommand::Batch { commands } => Some(commands),
            _ => None,
        }
    }

    fn leaf_weight(&self) -> usize {
        match self {
            OptionCommand::ApplyOptionEvents { events, .. } => events.len(),
            _ => 1,
        }
    }
}

impl SubmitResponse for OptionResponse {
    fn into_batch(self) -> Vec<Self> {
        self.batch
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::OptionOutcome;
    use matchengine_raft::order_book::Fixed;

    fn deposit(transfer_id: u128) -> OptionCommand {
        OptionCommand::CreditCollateral {
            transfer_id,
            user: 1,
            asset: 1,
            amount: Fixed::from_units(1),
        }
    }

    #[test]
    fn weights_isolate_bulk_pages() {
        let deposit = deposit(1);
        assert_eq!(command_weight(&deposit), 1);

        let events = OptionCommand::ApplyOptionEvents {
            target: 1,
            engine_id: 1,
            events: std::sync::Arc::new(Vec::new()),
        };
        assert_eq!(command_weight(&events), 1);

        let batch = OptionCommand::Batch {
            commands: vec![deposit.clone(), deposit],
        };
        assert_eq!(command_weight(&batch), 2);

        // The response enum keeps the new variant constructible.
        let response = OptionResponse {
            seq: 1,
            outcome: OptionOutcome::Batch { applied: 0 },
            records: Vec::new(),
            batch: Vec::new(),
        };
        assert!(response.is_ok());
    }

    #[test]
    fn batch_response_splits_per_command_replies() {
        let response = OptionResponse {
            seq: 3,
            outcome: OptionOutcome::Batch { applied: 1 },
            records: Vec::new(),
            batch: vec![
                OptionResponse {
                    seq: 2,
                    outcome: OptionOutcome::Batch { applied: 0 },
                    records: Vec::new(),
                    batch: Vec::new(),
                },
                OptionResponse {
                    seq: 3,
                    outcome: OptionOutcome::Batch { applied: 0 },
                    records: Vec::new(),
                    batch: Vec::new(),
                },
            ],
        };
        assert_eq!(response.into_batch().len(), 2);
    }
}
