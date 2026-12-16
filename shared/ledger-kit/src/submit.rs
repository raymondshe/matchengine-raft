//! Concurrent submit coalescing and WAL group commit.
//!
//! Every ledger write is one Raft entry: one WAL append and, in the durable
//! profile, one fsync. Callers that arrive together would otherwise pay that
//! cost one at a time, so a ~9 ms APFS fsync caps placement near 110 entries/s
//! no matter how many clients are waiting. This worker does two things:
//!
//! - It drains everything already queued into one product `Batch` command of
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
use openraft::BasicNode;
use openraft::RaftTypeConfig;
use openraft::errors::ClientWriteError;
use openraft::errors::Fatal;
use openraft::raft::WriteOption;
use openraft::storage::RaftStateMachine;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::oneshot;
use tonic::Status;

use crate::api::forward_status;

/// Upper bound on commands per Raft entry, matching the engine's 128-request
/// batch cap.
pub const MAX_BATCH_COMMANDS: usize = 128;

/// Weight budget for one entry. Small commands weigh one; event and fill
/// pages weigh their payload size so a bulk page never rides with unrelated
/// work. A nested batch weighs its sub-commands, not its list length.
pub const MAX_BATCH_WEIGHT: usize = 256;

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

/// Product command hooks used by the coalescer.
///
/// The coalescer only needs to wrap a list of commands in the product's
/// `Batch` variant, identify a nested batch for weight/count recursion and
/// report the payload weight of a leaf command.
pub trait SubmitCommand: Send + Sized + 'static {
    /// Wraps commands into the product's `Batch` command variant.
    fn batch(commands: Vec<Self>) -> Self;

    /// Returns the nested commands when `self` is a `Batch`, otherwise `None`.
    fn sub_commands(&self) -> Option<&[Self]> {
        None
    }

    /// Weight of a leaf command; 1 for ordinary commands, payload size for
    /// event/fill pages.
    fn leaf_weight(&self) -> usize {
        1
    }
}

/// Product response hook used to resolve one batched entry's per-command
/// responses.
pub trait SubmitResponse: Send + Sized + 'static {
    /// Returns the per-command responses carried by a `Batch` response.
    fn into_batch(self) -> Vec<Self>;
}

struct Pending<D, R> {
    command: D,
    reply: oneshot::Sender<Result<R, Status>>,
}

/// One Raft entry: the commands and the caller replies they resolve.
struct PlannedEntry<D, R> {
    commands: Vec<D>,
    replies: Vec<oneshot::Sender<Result<R, Status>>>,
}

impl<D, R> PlannedEntry<D, R> {
    fn new() -> Self {
        Self {
            commands: Vec::new(),
            replies: Vec::new(),
        }
    }

    fn push(&mut self, pending: Pending<D, R>) {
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
pub struct SubmitBatcher<D, R> {
    tx: mpsc::Sender<Pending<D, R>>,
}

impl<D, R> Clone for SubmitBatcher<D, R> {
    fn clone(&self) -> Self {
        Self {
            tx: self.tx.clone(),
        }
    }
}

impl<D, R> SubmitBatcher<D, R>
where
    D: SubmitCommand,
    R: SubmitResponse,
{
    /// Spawns the writer for one API server. The task exits when every
    /// `SubmitBatcher` clone (and therefore every submit path) is dropped.
    pub fn spawn<C, SM>(raft: openraft::Raft<C, SM>, api_port: u16, api_port_offset: u16) -> Self
    where
        C: RaftTypeConfig<D = D, R = R, Node = BasicNode>,
        SM: RaftStateMachine<C>,
    {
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

    pub async fn submit(&self, command: D) -> Result<R, Status> {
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

async fn run<C, SM, D, R>(
    mut rx: mpsc::Receiver<Pending<D, R>>,
    raft: openraft::Raft<C, SM>,
    api_port: u16,
    api_port_offset: u16,
    config: SubmitConfig,
) where
    C: RaftTypeConfig<D = D, R = R, Node = BasicNode>,
    SM: RaftStateMachine<C>,
    D: SubmitCommand,
    R: SubmitResponse,
{
    // A command that did not fit the previous entry's weight budget is carried
    // into the next one; `mpsc` has no push-back.
    let mut carry: Option<Pending<D, R>> = None;

    loop {
        let mut planned: Vec<PlannedEntry<D, R>> = Vec::with_capacity(config.entries_per_write);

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
        let payloads: Vec<D> = planned
            .iter_mut()
            .map(|entry| D::batch(std::mem::take(&mut entry.commands)))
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
fn build_entry<D, R>(
    first: Pending<D, R>,
    rx: &mut mpsc::Receiver<Pending<D, R>>,
) -> (PlannedEntry<D, R>, Option<Pending<D, R>>)
where
    D: SubmitCommand,
{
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
async fn complete_write<C, D, R, S>(
    mut stream: S,
    planned: Vec<PlannedEntry<D, R>>,
    api_port: u16,
    api_port_offset: u16,
) where
    C: RaftTypeConfig<D = D, R = R, Node = BasicNode>,
    D: SubmitCommand,
    R: SubmitResponse,
    S: futures::Stream<Item = Result<openraft::raft::WriteResult<C>, Fatal<C>>> + Unpin,
{
    let mut planned = planned.into_iter();
    let mut terminal: Option<Status> = None;

    loop {
        match stream.next().await {
            Some(Ok(Ok(write))) => {
                let Some(mut entry) = planned.next() else {
                    break;
                };
                let mut batch = SubmitResponse::into_batch(write.response);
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

fn map_write_error<C: RaftTypeConfig<Node = BasicNode>>(
    error: ClientWriteError<C>,
    api_port: u16,
    api_port_offset: u16,
) -> Status {
    match error {
        ClientWriteError::ForwardToLeader(forward)
        | ClientWriteError::LogEntryDiscarded(forward) => {
            forward_status(forward, api_port, api_port_offset)
        }
        other => Status::internal(other.to_string()),
    }
}

pub fn command_weight<D: SubmitCommand>(command: &D) -> usize {
    match command.sub_commands() {
        Some(commands) => commands
            .iter()
            .fold(0usize, |total, command| {
                total.saturating_add(command_weight(command))
            })
            .max(1),
        None => command.leaf_weight().max(1),
    }
}

/// Number of ordinary state-machine commands behind `command`. A batch counts
/// its sub-commands recursively so `ledger_submit_commands` keeps its meaning
/// when a client sends a batch through one `Submit`/`SubmitBatch`.
fn command_count<D: SubmitCommand>(command: &D) -> u64 {
    match command.sub_commands() {
        Some(commands) => commands.iter().map(command_count).sum::<u64>().max(1),
        None => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum TestCommand {
        Id(u128),
        Bulk { weight: usize },
        Batch(Vec<TestCommand>),
    }

    #[derive(Debug, PartialEq, Eq)]
    struct TestResponse {
        id: u128,
        batch: Vec<TestResponse>,
    }

    impl SubmitCommand for TestCommand {
        fn batch(commands: Vec<Self>) -> Self {
            Self::Batch(commands)
        }

        fn sub_commands(&self) -> Option<&[Self]> {
            match self {
                Self::Batch(commands) => Some(commands),
                _ => None,
            }
        }

        fn leaf_weight(&self) -> usize {
            match self {
                Self::Bulk { weight } => *weight,
                _ => 1,
            }
        }
    }

    impl SubmitResponse for TestResponse {
        fn into_batch(self) -> Vec<Self> {
            self.batch
        }
    }

    type TestQueue = (
        mpsc::Sender<Pending<TestCommand, TestResponse>>,
        mpsc::Receiver<Pending<TestCommand, TestResponse>>,
    );

    fn queued(commands: Vec<TestCommand>) -> TestQueue {
        let (tx, rx) = mpsc::channel(commands.len() + 1);
        for command in commands {
            let (reply, _response) = oneshot::channel();
            tx.try_send(Pending { command, reply }).unwrap();
        }
        (tx, rx)
    }

    fn id(command: &TestCommand) -> u128 {
        match command {
            TestCommand::Id(id) => *id,
            TestCommand::Bulk { .. } => panic!("unexpected bulk command"),
            TestCommand::Batch(_) => panic!("unexpected batch command"),
        }
    }

    fn wrapped_id(command: &TestCommand) -> u128 {
        match command {
            TestCommand::Batch(commands) => match &commands[0] {
                TestCommand::Id(id) => *id,
                other => panic!("unexpected wrapped command: {other:?}"),
            },
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn planner_fills_entries_in_dequeue_order() {
        let (_tx, mut rx) = queued((0..300).map(TestCommand::Id).collect());
        let first = rx.try_recv().unwrap();

        let (entry, carry) = build_entry(first, &mut rx);
        assert!(carry.is_none());
        assert_eq!(entry.len(), MAX_BATCH_COMMANDS);
        assert_eq!(id(&entry.commands[0]), 0);
        assert_eq!(
            id(&entry.commands[MAX_BATCH_COMMANDS - 1]),
            (MAX_BATCH_COMMANDS - 1) as u128
        );

        let (entry, carry) = build_entry(rx.try_recv().unwrap(), &mut rx);
        assert!(carry.is_none());
        assert_eq!(entry.len(), MAX_BATCH_COMMANDS);
        assert_eq!(id(&entry.commands[0]), MAX_BATCH_COMMANDS as u128);

        let (entry, carry) = build_entry(rx.try_recv().unwrap(), &mut rx);
        assert!(carry.is_none());
        assert_eq!(entry.len(), 300 - 2 * MAX_BATCH_COMMANDS);
        assert_eq!(id(&entry.commands[0]), (2 * MAX_BATCH_COMMANDS) as u128);
        assert_eq!(id(&entry.commands[entry.len() - 1]), 299);
    }

    #[test]
    fn weight_carries_a_command_into_the_next_entry() {
        // A 300-weight nested batch exceeds the per-entry weight budget, so
        // the id behind it must start the next entry rather than sharing.
        let bulk = TestCommand::Batch(vec![TestCommand::Bulk { weight: 300 }]);
        let (_tx, mut rx) = queued(vec![bulk, TestCommand::Id(7), TestCommand::Id(8)]);

        let (entry, carry) = build_entry(rx.try_recv().unwrap(), &mut rx);
        assert_eq!(entry.len(), 1);
        assert!(matches!(entry.commands[0], TestCommand::Batch(_)));
        let carry = carry.expect("id did not fit the bulk entry");

        let (entry, carry) = build_entry(carry, &mut rx);
        assert!(carry.is_none());
        assert_eq!(entry.len(), 2);
        assert_eq!(id(&entry.commands[0]), 7);
        assert_eq!(id(&entry.commands[1]), 8);
    }

    #[test]
    fn weights_isolate_bulk_pages_and_count_batches() {
        let single = TestCommand::Id(1);
        assert_eq!(command_weight(&single), 1);
        assert_eq!(command_count(&single), 1);

        let empty_bulk = TestCommand::Bulk { weight: 0 };
        assert_eq!(command_weight(&empty_bulk), 1);

        let events = TestCommand::Bulk { weight: 10 };
        assert_eq!(command_weight(&events), 10);
        // A bulk leaf is still one ordinary state-machine command.
        assert_eq!(command_count(&events), 1);

        let batch = TestCommand::Batch(vec![single.clone(), TestCommand::Id(2)]);
        assert_eq!(command_weight(&batch), 2);
        assert_eq!(command_count(&batch), 2);

        let nested = TestCommand::Batch(vec![
            batch,
            TestCommand::Batch(Vec::new()),
            TestCommand::Bulk { weight: 3 },
        ]);
        assert_eq!(command_weight(&nested), 2 + 1 + 3);
        assert_eq!(command_count(&nested), 2 + 1 + 1);
    }

    #[test]
    fn batch_construction_keeps_payload_order() {
        let batch = TestCommand::batch(vec![TestCommand::Id(1), TestCommand::Id(2)]);
        assert_eq!(wrapped_id(&batch), 1);
        match batch {
            TestCommand::Batch(commands) => {
                assert_eq!(commands.len(), 2);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn response_splits_per_command_batch() {
        let response = TestResponse {
            id: 0,
            batch: vec![
                TestResponse {
                    id: 1,
                    batch: Vec::new(),
                },
                TestResponse {
                    id: 2,
                    batch: Vec::new(),
                },
            ],
        };
        let batch = response.into_batch();
        assert_eq!(
            batch.iter().map(|response| response.id).collect::<Vec<_>>(),
            vec![1, 2]
        );
    }
}
