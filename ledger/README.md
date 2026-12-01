# matchengine-ledger

Internal, Raft-replicated asset ledger for the order system. This is an early
implementation of the design in
[`docs/IN_MEMORY_ASSET_MANAGEMENT.md`](../docs/IN_MEMORY_ASSET_MANAGEMENT.md) and the plan in
[`docs/LEDGER_RAFT_IMPLEMENTATION.md`](../docs/LEDGER_RAFT_IMPLEMENTATION.md).

## What it is

The matching engine is balance-agnostic: it matches orders and reports exact fills and fees but
holds no accounts, freezes or balances. `matchengine-ledger` is the separate authority that owns
them:

- an in-memory, double-entry ledger with `available`/`held` buckets, deposits, withdrawals,
  reserves, releases, transfers and order intents;
- a fixed 3/5-voter OpenRaft group per cell; the leader is the single writer and followers apply the
  same log;
- a durable Raft log plus state-machine snapshots; PostgreSQL is planned as an asynchronous
  projection, not the order-path authority;
- a binary internal API (`Submit`, `GetAccount`, `GetOrder`, `GetOrderBySequence`, `GetCursor`,
  `PendingOutbox`) and a node binary.

## Where it fits

[![Order system, clearing and match engine — ledger integration](../docs/order-clearing-engine.png)](../docs/order-clearing-engine.html)

```text
order-system BFF ──► ledger PlaceIntent ──► outbox dispatcher ──► engine /write
                         │
clearing ───────────────► ledger SettleFill/SettleBatch ──► postings
                         │
                         └──► async PostgreSQL projection (next)
```

The order system should call the ledger for `PlaceIntent`/cancel/amend and read balances from it;
clearing should submit idempotent settlement instructions. The current slice implements the order
intent/outbox state machine, fills, engine event ingestion, batch settlement, Raft transport/API and
snapshots; the dispatcher, clearing policy service and PostgreSQL projector are the next milestones.
The demo order desk still computes labelled estimates and is not wired to this service yet.

## Order intent lifecycle

`PlaceIntent` is one Raft entry: it validates the order shape, moves the worst-case freeze from
`available` to `held`, creates an `OrderIntent` and appends a `Submit` outbox record. A retry with
the same `(user, target, client_key)` and identical terms returns the original intent; a changed
payload is rejected with `duplicate_client_key`. The engine submission is an idempotent outbox saga:

1. the dispatcher reads `PendingOutbox`, calls the engine with the same client key and appends
   `BindOrder` (accepted) or `RejectOrder` (definite failure);
2. `CancelIntent`/`AmendIntent` append their own outbox records; a cancel never releases the hold
   until the engine confirms a terminal event, and an amend reserves an increase before dispatch;
3. `SettleFill` settles both order sides and fees in one entry, consumes the holds, advances
   `filled_volume`, releases a buy's price improvement when the order fills, and dedupes by
   `(engine_id, log_index, ordinal)` with a payload hash;
4. unknown engine outcomes keep the hold; `ConfirmAmend`/`RejectAmend` release or apply the
   reserved delta only after the outcome is known.

A fill that arrives while an amend is pending is rejected with `amend_pending`; the ingestor blocks
the page and retries after `ConfirmAmend`. This is the one deliberate ordering constraint in the
slice.

## Engine event ingestion

`src/ingest.rs` is the bridge from the engine event log to the ledger. It reads pages in
`(log_index, ordinal)` order over the binary gRPC `StreamEvents` RPC (or the JSON `/events` API),
validates exact notional/fee fields, converts each event to a compact `EngineEvent`, and submits one
`ApplyEngineEvents` command per page. The ledger stores the durable cursor in the same Raft entry as
the postings, so a crash cannot advance the cursor without settling the page.

- **CL1** runs the ingestor beside the ledger leader with `RaftLedgerSink`; standard spot fills settle
  directly. The ledger node accepts optional `--engine-addr`, `--engine-id` and `--target` flags.
  The gRPC source connects to the gRPC port derived from `--engine-addr`; point it at the current
  engine leader, or use the JSON `/events` source for HTTP leader discovery.
- **CL2** runs the same worker with a ledger client, or a clearing service that submits
  `SettleBatch`; the ledger validates and posts, and clearing never writes balances directly.
- **Blocked, not skipped.** An unknown fill sequence, an overflowed notional/fee, or a cursor older than
  the retained engine window stops the page and is retried. The cursor does not advance, so the fill
  cannot be lost. A reconciler/dispatcher must bind the missing order or repair the target before the
  stream resumes.
- **Idempotent.** Replaying a page after a crash is a no-op for every already-applied event; the
  ledger returns `applied`/`skipped` counters and the cursor.
- **Atomic batches.** `ApplyEngineEvents` and `SettleBatch` stage a clone so a later failure cannot
  leave earlier postings applied. The copy-on-write overlay is the performance follow-up.
- **Lifecycle vs fills.** A `Rested`, `Triggered` or `Rejected` event for an order the ledger has not
  bound is ignored (the dispatcher/outbox owns that intent). A fill, `Cancelled`, `Expired` or
  `Amended` event for an unknown sequence blocks; it is never silently applied.

## Current slice

- `LedgerTypeConfig` for OpenRaft 0.10.
- Fixed-width command/response fields; the command enum is `Clone` rather than `Copy` because
  `SettleBatch` and `ApplyEngineEvents` carry one `Vec` for an atomic batch.
- Double-entry `LedgerState`: deposits, withdrawals, reserves, releases, transfers and order
  intents with holds and an in-ledger outbox.
- `FxHashMap` hot apply; canonical sorted snapshot/state-hash representation.
- Persistent `LedgerStateMachine` snapshots with magic/version/CRC.
- Direct reuse of `matchengine_raft::store::LogStore<LedgerTypeConfig>`.
- One-node Raft harness with restart/snapshot recovery tests.
- Versioned postcard wire codec and `wire` benchmark.
- Internal gRPC ledger API (`Submit`, `GetAccount`, `GetOrder`, `GetOrderBySequence`, `GetCursor`,
  `PendingOutbox`) using `bytes`/postcard payloads.
- gRPC Raft transport: unary AppendEntries/Vote/PreVote and chunked InstallSnapshot.
- Three-voter cluster test with leader kill and post-failover writes.
- Forced-snapshot + purged-log learner test proving chunked snapshot install.
- Node binary with Raft/API servers, optional CL1 engine ingestion and `--init`/`--members`
  bootstrap.
- `ingestor` binary for a standalone gRPC/HTTP settlement worker.
- Sequence index, replicated engine cursor, `ApplyEngineEvents`, `SettleBatch` and
  `SettleFill`; maker/taker fees post to the fee account.

Order lifecycle commands: `PlaceIntent`, `CancelIntent`, `AmendIntent`, `BindOrder`, `RejectOrder`,
`CancelOrder`, `ExpireOrder`, `ConfirmAmend`, `RejectAmend`, `SettleFill`, `SettleBatch` and
`ApplyEngineEvents`.

Not implemented yet: the dispatcher worker, a separate clearing policy service, PostgreSQL
projection/reconciliation, an asset registry, role-specific gRPC channels and streaming
AppendEntries.

## Run

From this directory:

```shell
cargo test
cargo bench --bench wire
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings

# One-node dev ledger:
cargo run --bin ledger -- --id 1 --init \
  --api-addr 127.0.0.1:27000 --raft-addr 127.0.0.1:27001 \
  --data-dir /tmp/matchengine-ledger

# Standalone settlement worker (CL2-style; use --transport http for JSON /events):
cargo run --bin ingestor -- \
  --ledger-addr 127.0.0.1:27000 \
  --engine-addr 127.0.0.1:21001 --engine-id 1 --target 1
```

`cargo bench --bench wire` prints postcard vs JSON encoded sizes and ns/op for the command and
response. The local baseline is recorded in the implementation doc §8.4.

## Compatibility

Wire and snapshot versions are both 3. The ingestion slice added engine cursors, sequence indexes
and settlement batches, so a data directory written by the version-2 intent slice is rejected.
Wipe the ledger `--data-dir` when moving a development node across this change. There is no mixed
wire-version cluster support yet.

## Dependency pins

OpenRaft `0.10.0` is pinned exactly, together with `openraft-rt = "=0.10.0"` and
`openraft-rt-tokio = "=0.10.0"`. A caret dependency picks 0.10.2 for the runtime crates and fails
against the 0.10.0 APIs.

## Layout

```text
src/types.rs                 command/response/error/order-intent/event types
src/state.rs                 double-entry state, sequences, cursors and canonical snapshots
src/ingest.rs                engine event task, gRPC/HTTP sources and ledger sinks
src/wire.rs                  versioned postcard encode/decode
src/bin/ledger.rs            node binary (Raft + API + optional CL1 ingest)
src/store/state_machine.rs   RaftStateMachine + durable snapshot
src/network/mod.rs           no-op peer network for the one-node slice
src/network/grpc.rs          gRPC Raft transport + server
src/api.rs                   internal gRPC ledger API
src/client.rs                internal gRPC ledger client
src/bin/ingestor.rs          standalone settlement ingestor
tests/single_node.rs         one-node Raft/restart/API/event tests
tests/ingest_e2e.rs          real engine -> event stream -> ledger settlement
tests/cluster.rs             three-voter replication/failover test
benches/wire.rs              serialization microbenchmark
```
