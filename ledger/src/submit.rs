//! Concurrent submit coalescing and WAL group commit.
//!
//! Every ledger write is one Raft entry: one WAL append and, in the durable
//! profile, one fsync. Callers that arrive together would otherwise pay that
//! cost one at a time, so a ~9 ms APFS fsync caps placement near 110 entries/s
//! no matter how many clients are waiting. This worker does two things:
//!
//! - It drains everything already queued into one [`LedgerCommand::Batch`] of
//!   up to [`MAX_BATCH_COMMANDS`] commands, so one entry carries many writes.
//! - It drains a bounded window of those entries into one
//!   [`openraft::Raft::client_write_many`] call, so one Raft append and one
//!   fsync cover several entries. OpenRaft appends the payloads of one call at
//!   consecutive log indexes in payload order, and the writer calls it in
//!   dequeue order, so the log order stays the submission order.
//!
//! Batching is opportunistic: the worker never sleeps to fill a batch, so a
//! single caller sees the same one-entry latency as before, while load grows
//! the entry and the window to whatever is already waiting. Sub-commands keep
//! their own state sequence and response, so this is purely a storage and
//! transport optimization.
//!
//! Only one `client_write_many` call is in flight at a time. The WAL holds its
//! disk lock across the append and fsync, so a second call cannot overlap the
//! first one's disk work; measured on a 3-node every-append cluster, a second
//! in-flight call was slower at every concurrency tested because it split the
//! queue into more, smaller appends. The batching window is therefore entries
//! per call, not calls in flight.
//!
//! `LEDGER_SUBMIT_ENTRIES_PER_WRITE` (default
//! [`DEFAULT_ENTRIES_PER_WRITE`], 1..=64) tunes that window. Eight matched the
//! engine's batch cap and measured best; 16 and 32 added apply latency without
//! raising the durable append rate.

use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use futures::StreamExt;
use openraft::errors::ClientWriteError;
use openraft::errors::Fatal;
use openraft::raft::WriteOption;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TryRecvError;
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
/// work. A nested `Batch` weighs its sub-commands, not its list length.
pub(crate) const MAX_BATCH_WEIGHT: usize = 256;

/// Default entries submitted by one `client_write_many` call.
pub const DEFAULT_ENTRIES_PER_WRITE: usize = 8;

/// Raft entries written by every submit coalescer in this process.
pub static SUBMIT_BATCHES: AtomicU64 = AtomicU64::new(0);
/// Commands carried by those entries.
pub static SUBMIT_COMMANDS: AtomicU64 = AtomicU64::new(0);
/// `client_write_many` calls that carried at least one entry.
pub static SUBMIT_WRITES: AtomicU64 = AtomicU64::new(0);
/// Largest number of entries one `client_write_many` call carried.
pub static SUBMIT_MAX_ENTRIES: AtomicU64 = AtomicU64::new(0);
/// Largest number of commands one `client_write_many` call carried.
pub static SUBMIT_MAX_WRITE_COMMANDS: AtomicU64 = AtomicU64::new(0);

struct Pending {
    command: LedgerCommand,
    reply: oneshot::Sender<Result<LedgerResponse, Status>>,
}

/// One Raft entry: the commands and the caller replies they resolve.
struct PlannedEntry {
    commands: Vec<LedgerCommand>,
    replies: Vec<oneshot::Sender<Result<LedgerResponse, Status>>>,
}

impl PlannedEntry {
    fn new() -> Self {
        Self {
            commands: Vec::new(),
            replies: Vec::new(),
        }
    }

    fn push(&mut self, pending: Pending) {
        self.commands.push(pending.command);
        self.replies.push(pending.reply);
    }

    fn len(&self) -> usize {
        self.replies.len()
    }

    fn fail(&mut self, status: &Status) {
        for reply in self.replies.drain(..) {
            let _ = reply.send(Err(status.clone()));
        }
    }
}

/// Handle used by the gRPC API to queue a write behind the coalescer.
#[derive(Clone)]
pub struct SubmitBatcher {
    tx: mpsc::Sender<Pending>,
}

impl SubmitBatcher {
    /// Spawns the writer for one API server. The task exits when every
    /// `SubmitBatcher` clone (and therefore every submit path) is dropped.
    pub fn spawn(raft: LedgerRaft, api_port: u16, api_port_offset: u16) -> Self {
        let (tx, rx) = mpsc::channel(4096);
        tokio::spawn(run(
            rx,
            raft,
            api_port,
            api_port_offset,
            SubmitConfig::from_env(),
        ));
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

#[derive(Clone, Copy, Debug)]
struct SubmitConfig {
    entries_per_write: usize,
}

impl SubmitConfig {
    fn from_env() -> Self {
        Self {
            entries_per_write: env_limit(
                "LEDGER_SUBMIT_ENTRIES_PER_WRITE",
                DEFAULT_ENTRIES_PER_WRITE,
                1,
                64,
            ),
        }
    }
}

fn env_limit(name: &str, default: usize, min: usize, max: usize) -> usize {
    match std::env::var(name) {
        Ok(value) => match value.parse::<usize>() {
            Ok(parsed) if (min..=max).contains(&parsed) => parsed,
            _ => {
                tracing::warn!(
                    variable = name,
                    value = %value,
                    default,
                    "ignoring invalid submit tuning value"
                );
                default
            }
        },
        Err(_) => default,
    }
}

async fn run(
    mut rx: mpsc::Receiver<Pending>,
    raft: LedgerRaft,
    api_port: u16,
    api_port_offset: u16,
    config: SubmitConfig,
) {
    // A command that did not fit the previous entry's weight budget is carried
    // into the next one; `mpsc` has no push-back.
    let mut carry: Option<Pending> = None;

    loop {
        let mut planned: Vec<PlannedEntry> = Vec::with_capacity(config.entries_per_write);

        while planned.len() < config.entries_per_write {
            let first = match carry.take() {
                Some(first) => first,
                None => match rx.try_recv() {
                    Ok(first) => first,
                    Err(TryRecvError::Empty) if !planned.is_empty() => break,
                    Err(TryRecvError::Empty) => match rx.recv().await {
                        Some(first) => first,
                        None => break,
                    },
                    Err(TryRecvError::Disconnected) => break,
                },
            };
            let (entry, next_carry) = build_entry(first, &mut rx);
            carry = next_carry;
            planned.push(entry);
        }

        if planned.is_empty() {
            return;
        }

        let entries = planned.len() as u64;
        let commands: u64 = planned
            .iter()
            .map(|entry| entry.commands.iter().map(command_count).sum::<u64>())
            .sum();
        let payloads: Vec<LedgerCommand> = planned
            .iter_mut()
            .map(|entry| LedgerCommand::Batch {
                commands: std::mem::take(&mut entry.commands),
            })
            .collect();

        match raft
            .client_write_many(payloads, WriteOption::default())
            .await
        {
            Ok(stream) => {
                SUBMIT_BATCHES.fetch_add(entries, Ordering::Relaxed);
                SUBMIT_COMMANDS.fetch_add(commands, Ordering::Relaxed);
                SUBMIT_WRITES.fetch_add(1, Ordering::Relaxed);
                SUBMIT_MAX_ENTRIES.fetch_max(entries, Ordering::Relaxed);
                SUBMIT_MAX_WRITE_COMMANDS.fetch_max(commands, Ordering::Relaxed);

                complete_write(stream, planned, api_port, api_port_offset).await;
            }
            Err(fatal) => {
                let status = Status::unavailable(fatal.to_string());
                for mut entry in planned {
                    entry.fail(&status);
                }
            }
        }
    }
}

/// Fills one entry from `first` plus whatever already queued. Returns the
/// command that did not fit the weight budget, if any.
fn build_entry(
    first: Pending,
    rx: &mut mpsc::Receiver<Pending>,
) -> (PlannedEntry, Option<Pending>) {
    let mut entry = PlannedEntry::new();
    let mut weight = command_weight(&first.command);
    entry.push(first);

    while entry.len() < MAX_BATCH_COMMANDS {
        let next = match rx.try_recv() {
            Ok(next) => next,
            Err(_) => break,
        };
        let next_weight = command_weight(&next.command);
        if weight.saturating_add(next_weight) > MAX_BATCH_WEIGHT {
            return (entry, Some(next));
        }
        weight = weight.saturating_add(next_weight);
        entry.push(next);
    }

    (entry, None)
}

/// Resolves one `client_write_many` stream, in payload order, into the caller
/// replies of each planned entry.
async fn complete_write<S>(
    mut stream: S,
    planned: Vec<PlannedEntry>,
    api_port: u16,
    api_port_offset: u16,
) where
    S: futures::Stream<
            Item = Result<
                openraft::raft::WriteResult<crate::LedgerTypeConfig>,
                Fatal<crate::LedgerTypeConfig>,
            >,
        > + Unpin,
{
    let mut planned = planned.into_iter();
    let mut terminal: Option<Status> = None;

    loop {
        match stream.next().await {
            Some(Ok(Ok(write))) => {
                let Some(mut entry) = planned.next() else {
                    break;
                };
                let mut batch = write.response.batch;
                if batch.len() != entry.len() {
                    // Applying a batch always yields one response per command;
                    // a mismatch means the state machine and this worker
                    // disagree about the entry, so fail closed instead of
                    // returning a response to the wrong caller.
                    let status =
                        Status::internal("ledger batch response count does not match commands");
                    entry.fail(&status);
                    continue;
                }
                for (reply, response) in entry.replies.drain(..).zip(batch.drain(..)) {
                    let _ = reply.send(Ok(response));
                }
            }
            Some(Ok(Err(error))) => {
                let Some(mut entry) = planned.next() else {
                    break;
                };
                let status = map_write_error(error, api_port, api_port_offset);
                entry.fail(&status);
            }
            Some(Err(fatal)) => {
                terminal = Some(Status::unavailable(fatal.to_string()));
                break;
            }
            None => break,
        }
    }

    if let Some(status) = terminal {
        for mut entry in planned {
            entry.fail(&status);
        }
        return;
    }

    // A stream that ends before every payload yields a result leaves those
    // callers without a response; fail closed rather than hanging.
    for mut entry in planned {
        let status = Status::internal("ledger write stream ended before the entry applied");
        entry.fail(&status);
    }
}

fn map_write_error(
    error: ClientWriteError<crate::LedgerTypeConfig>,
    api_port: u16,
    api_port_offset: u16,
) -> Status {
    match error {
        ClientWriteError::ForwardToLeader(forward)
        | ClientWriteError::LogEntryDiscarded(forward) => {
            crate::api::forward_status(forward, api_port, api_port_offset)
        }
        other => Status::internal(other.to_string()),
    }
}

pub(crate) fn command_weight(command: &LedgerCommand) -> usize {
    match command {
        LedgerCommand::ApplyEngineEvents { events, .. } => events.len().max(1),
        LedgerCommand::SettleBatch { fills, .. } => fills.len().max(1),
        LedgerCommand::Batch { commands } => commands
            .iter()
            .fold(0usize, |total, command| {
                total.saturating_add(command_weight(command))
            })
            .max(1),
        _ => 1,
    }
}

/// Number of ordinary state-machine commands behind `command`. A `Batch`
/// counts its sub-commands recursively so `ledger_submit_commands` keeps its
/// meaning when a client sends a batch through one `Submit`/`SubmitBatch`.
fn command_count(command: &LedgerCommand) -> u64 {
    match command {
        LedgerCommand::Batch { commands } => commands.iter().map(command_count).sum::<u64>().max(1),
        _ => 1,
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

    fn queued(commands: Vec<LedgerCommand>) -> (mpsc::Sender<Pending>, mpsc::Receiver<Pending>) {
        let (tx, rx) = mpsc::channel(commands.len() + 1);
        for command in commands {
            let (reply, _response) = oneshot::channel();
            tx.try_send(Pending { command, reply }).unwrap();
        }
        (tx, rx)
    }

    fn external_ref(command: &LedgerCommand) -> u128 {
        match command {
            LedgerCommand::Deposit { external_ref, .. } => *external_ref,
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn planner_fills_entries_in_dequeue_order() {
        let (_tx, mut rx) = queued((0..300).map(deposit).collect());
        let first = rx.try_recv().unwrap();

        let (entry, carry) = build_entry(first, &mut rx);
        assert!(carry.is_none());
        assert_eq!(entry.len(), MAX_BATCH_COMMANDS);
        assert_eq!(external_ref(&entry.commands[0]), 0);
        assert_eq!(
            external_ref(&entry.commands[MAX_BATCH_COMMANDS - 1]),
            (MAX_BATCH_COMMANDS - 1) as u128
        );

        let (entry, carry) = build_entry(rx.try_recv().unwrap(), &mut rx);
        assert!(carry.is_none());
        assert_eq!(entry.len(), MAX_BATCH_COMMANDS);
        assert_eq!(external_ref(&entry.commands[0]), MAX_BATCH_COMMANDS as u128);

        let (entry, carry) = build_entry(rx.try_recv().unwrap(), &mut rx);
        assert!(carry.is_none());
        assert_eq!(entry.len(), 300 - 2 * MAX_BATCH_COMMANDS);
        assert_eq!(
            external_ref(&entry.commands[0]),
            (2 * MAX_BATCH_COMMANDS) as u128
        );
        assert_eq!(external_ref(&entry.commands[entry.len() - 1]), 299);
    }

    #[test]
    fn weight_carries_a_command_into_the_next_entry() {
        // A 300-command nested batch exceeds the per-entry weight budget, so
        // the deposit behind it must start the next entry rather than sharing.
        let bulk = LedgerCommand::Batch {
            commands: (0..300).map(deposit).collect(),
        };
        let (_tx, mut rx) = queued(vec![bulk, deposit(7), deposit(8)]);

        let (entry, carry) = build_entry(rx.try_recv().unwrap(), &mut rx);
        assert_eq!(entry.len(), 1);
        assert!(matches!(entry.commands[0], LedgerCommand::Batch { .. }));
        let carry = carry.expect("deposit did not fit the bulk entry");

        let (entry, carry) = build_entry(carry, &mut rx);
        assert!(carry.is_none());
        assert_eq!(entry.len(), 2);
        assert_eq!(external_ref(&entry.commands[0]), 7);
        assert_eq!(external_ref(&entry.commands[1]), 8);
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
}
