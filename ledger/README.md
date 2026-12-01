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
  reserves, releases and transfers;
- a fixed 3/5-voter OpenRaft group per cell; the leader is the single writer and followers apply the
  same log;
- a durable Raft log plus state-machine snapshots; PostgreSQL is planned as an asynchronous
  projection, not the order-path authority;
- a binary internal API (`Submit`/`GetAccount`) and a node binary.

## Where it fits

```text
order-system BFF ──► ledger PlaceIntent ──► engine /write
                         │
clearing ───────────────► ledger SettleFill ──► postings
                         │
                         └──► async PostgreSQL projection (next)
```

The order system should call the ledger for `PlaceIntent`/cancel/amend and read balances from it;
clearing should submit idempotent settlement instructions. The current slice implements the state
machine, Raft transport/API and snapshots; the intent/outbox, engine ingestion, dispatcher and
projector are the next milestones. The demo order desk still computes labelled estimates and is not
wired to this service yet.

## Current slice

- `LedgerTypeConfig` for OpenRaft 0.10.
- Fixed-width, `Copy` `LedgerCommand`/`LedgerResponse`; no strings on the success path.
- Double-entry `LedgerState`: deposits, withdrawals, reserves, releases and transfers.
- `FxHashMap` hot apply; canonical sorted snapshot/state-hash representation.
- Persistent `LedgerStateMachine` snapshots with magic/version/CRC.
- Direct reuse of `matchengine_raft::store::LogStore<LedgerTypeConfig>`.
- One-node Raft harness with restart/snapshot recovery tests.
- Versioned postcard wire codec and `wire` benchmark.
- Internal gRPC ledger API (`Submit`, `GetAccount`) using `bytes`/postcard payloads.
- gRPC Raft transport: unary AppendEntries/Vote/PreVote and chunked InstallSnapshot.
- Three-voter cluster test with leader kill and post-failover writes.
- Forced-snapshot + purged-log learner test proving chunked snapshot install.
- Node binary with Raft/API servers and `--init`/`--members` bootstrap.

Not implemented yet: intents/outbox, engine event ingestion, dispatcher, PostgreSQL projector,
reconciliation, role-specific gRPC channels, streaming AppendEntries.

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
```

`cargo bench --bench wire` prints postcard vs JSON encoded sizes and ns/op for the command and
response. The local baseline is recorded in the implementation doc §8.4.

## Dependency pins

OpenRaft `0.10.0` is pinned exactly, together with `openraft-rt = "=0.10.0"` and
`openraft-rt-tokio = "=0.10.0"`. A caret dependency picks 0.10.2 for the runtime crates and fails
against the 0.10.0 APIs.

## Layout

```text
src/types.rs                 command/response/error types
src/state.rs                 double-entry state and canonical snapshots
src/wire.rs                  versioned postcard encode/decode
src/bin/ledger.rs            node binary (Raft + API servers)
src/store/state_machine.rs   RaftStateMachine + durable snapshot
src/network/mod.rs           no-op peer network for the one-node slice
src/network/grpc.rs          gRPC Raft transport + server
src/api.rs                   internal gRPC ledger API
src/client.rs                internal gRPC ledger client
tests/single_node.rs         one-node Raft/restart/API tests
tests/cluster.rs             three-voter replication/failover test
benches/wire.rs              serialization microbenchmark
```
