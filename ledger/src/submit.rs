//! Concurrent submit coalescing.
//!
//! Every ledger write is one Raft entry: one WAL append and, in the durable
//! profile, one fsync. Callers that arrive together would otherwise pay that
//! cost one at a time, so a ~2 ms fsync caps placement near 500 writes/s no
//! matter how many clients are waiting. This worker drains everything already
//! queued behind the in-flight entry into the next [`LedgerCommand::Batch`],
//! so one append/fsync covers up to [`MAX_BATCH_COMMANDS`] writes.
//!
//! Batching is opportunistic: the worker never sleeps to fill a batch, so a
//! single caller sees exactly the same latency as before (a batch of one),
//! while load grows the batch to whatever is already waiting. Sub-commands
//! keep their own state sequence and response, so this is purely a storage
//! and transport optimization.

use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tonic::Status;

use crate::LedgerRaft;
use crate::types::LedgerCommand;
use crate::types::LedgerResponse;

/// Upper bound on commands per Raft entry, matching the engine's 128-request
/// batch cap.
pub const MAX_BATCH_COMMANDS: usize = 128;

/// Weight budget for one entry. Small commands weigh one; event and fill
/// pages weigh their payload size so a bulk page never rides with unrelated
/// work.
const MAX_BATCH_WEIGHT: usize = 256;

/// Entries written by every submit coalescer in this process.
pub static SUBMIT_BATCHES: AtomicU64 = AtomicU64::new(0);
/// Commands carried by those entries.
pub static SUBMIT_COMMANDS: AtomicU64 = AtomicU64::new(0);

struct Pending {
    command: LedgerCommand,
    reply: oneshot::Sender<Result<LedgerResponse, Status>>,
}

/// Handle used by the gRPC API to queue a write behind the coalescer.
#[derive(Clone)]
pub struct SubmitBatcher {
    tx: mpsc::Sender<Pending>,
}

impl SubmitBatcher {
    /// Spawns the writer for one API server. The task exits when every
    /// `SubmitBatcher` clone (and therefore every submit path) is dropped.
    pub fn spawn(raft: LedgerRaft, api_port: u16) -> Self {
        let (tx, rx) = mpsc::channel(4096);
        tokio::spawn(run(rx, raft, api_port));
        Self { tx }
    }

    pub async fn submit(&self, command: LedgerCommand) -> Result<LedgerResponse, Status> {
        let (reply, response) = oneshot::channel();
        self.tx
            .send(Pending { command, reply })
            .await
            .map_err(|_| Status::unavailable("ledger submit worker stopped"))?;
        response
            .await
            .map_err(|_| Status::unavailable("ledger submit worker stopped"))?
    }
}

async fn run(mut rx: mpsc::Receiver<Pending>, raft: LedgerRaft, api_port: u16) {
    // A command that did not fit the previous entry's weight budget is carried
    // into the next one; `mpsc` has no push-back.
    let mut carry = None;
    loop {
        let first = match carry.take() {
            Some(pending) => pending,
            None => match rx.recv().await {
                Some(pending) => pending,
                None => return,
            },
        };
        let mut pending = vec![first];
        let mut weight = command_weight(&pending[0].command);
        while pending.len() < MAX_BATCH_COMMANDS {
            let next = match rx.try_recv() {
                Ok(next) => next,
                Err(_) => break,
            };
            let next_weight = command_weight(&next.command);
            if weight.saturating_add(next_weight) > MAX_BATCH_WEIGHT {
                carry = Some(next);
                break;
            }
            weight = weight.saturating_add(next_weight);
            pending.push(next);
        }

        let commands = pending.len() as u64;
        SUBMIT_BATCHES.fetch_add(1, Ordering::Relaxed);
        SUBMIT_COMMANDS.fetch_add(commands, Ordering::Relaxed);

        let (commands, replies): (Vec<_>, Vec<_>) = pending
            .into_iter()
            .map(|pending| (pending.command, pending.reply))
            .unzip();
        match raft.client_write(LedgerCommand::Batch { commands }).await {
            Ok(response) => {
                let mut batch = response.data.batch;
                if batch.len() != replies.len() {
                    // Applying a batch always yields one response per command;
                    // a mismatch means the state machine and this worker
                    // disagree about the entry, so fail closed instead of
                    // returning a response to the wrong caller.
                    let status =
                        Status::internal("ledger batch response count does not match commands");
                    for reply in replies {
                        let _ = reply.send(Err(status.clone()));
                    }
                    continue;
                }
                for (reply, response) in replies.into_iter().zip(batch.drain(..)) {
                    let _ = reply.send(Ok(response));
                }
            }
            Err(error) => {
                let status = crate::api::map_client_write_error(error, api_port);
                for reply in replies {
                    let _ = reply.send(Err(status.clone()));
                }
            }
        }
    }
}

fn command_weight(command: &LedgerCommand) -> usize {
    match command {
        LedgerCommand::ApplyEngineEvents { events, .. } => events.len().max(1),
        LedgerCommand::SettleBatch { fills, .. } => fills.len().max(1),
        LedgerCommand::Batch { commands } => commands.len().max(1),
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::LedgerOutcome;
    use matchengine_raft::order_book::Fixed;

    #[test]
    fn weights_isolate_bulk_pages() {
        let deposit = LedgerCommand::Deposit {
            user: 1,
            asset: 1,
            amount: Fixed::from_units(1),
            external_ref: 1,
        };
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
}
