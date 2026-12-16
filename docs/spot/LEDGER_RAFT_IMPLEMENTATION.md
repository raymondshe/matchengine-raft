# Ledger Raft implementation plan

**Status:** implementation blueprint; slices 0–4 are implemented in `ledger/` (one-node state machine, order intents/outbox and lifecycle, engine event ingestion and cursor, batch settlement, gRPC API, three-voter Raft transport and snapshot install). The order-system BFF defaults to ledger-only mutation for targets with a ledger address; [`ENGINE_WRITE_OWNERSHIP.md`](../ENGINE_WRITE_OWNERSHIP.md) records the handoff and the outbox dispatcher is the sole engine writer (#37f). A standalone `dispatcher` drains committed intents with a replicated claim/lease (snapshot v7), while the clearing policy service and projector remain.

**Date:** 2026-12-01

**Parent design:** [`IN_MEMORY_ASSET_MANAGEMENT.md`](./IN_MEMORY_ASSET_MANAGEMENT.md)

**Decision:** the ledger service is an OpenRaft group (3 voters in production, 1 in development), reusing the MatchEngine's proven Raft patterns and, where possible, its code.

**Storage scaling:** the in-memory state/full-snapshot strategy and the TiKV/durable-state
alternatives are analysed in [`LEDGER_SCALING.md`](../LEDGER_SCALING.md); tracked as TODO #43.

**Implemented:** `ledger/` has `LedgerTypeConfig`, fixed-width command/response fields (the command
enum is `Clone`; batch commands carry one `Vec`), a double-entry `LedgerState` with `FxHashMap`
apply and canonical snapshots, a `RaftStateMachine` with persistent snapshots, direct reuse of
`matchengine_raft::store::LogStore`, a one-node Raft harness, a `bytes`/postcard gRPC ledger API, a
gRPC Raft transport (bidirectional AppendStream, unary AppendEntries/Vote/PreVote, role-specific
replication/heartbeat/snapshot channels and chunked InstallSnapshot), a node binary, a
three-voter leader-kill test, a three-voter place/fill/cancel acceptance test and a late-learner
snapshot-install test. It also has `PlaceIntent`
(reserve + intent + outbox in one entry), scoped idempotency, cancel/amend with delta reserve and
confirmation, `SettleFill`/`SettleBatch` for both sides with fees, fill dedupe and a randomized
lifecycle invariant test. The engine ingestor reads gRPC `StreamEvents` or JSON `/events` in log
order, stores the cursor in the same Raft entry as the postings, blocks on unknown sequences or
unavailable exact fields, follows a failed-over leader through `NodeStatus`, and supports CL1
in-process or CL2 clearing-side submission. The dispatcher claims a page with a short replicated
lease (snapshot v7) so replicas can share recovery work without duplicating engine calls across a
leader change.
The clearing policy service, PostgreSQL projector, Raft read policy (`read_index`/lease) and
per-stream transport counters are the next slices. The admin/membership RPCs, status listener,
`min_seq` read barrier, quorum-loss fail-closed and log-reversion evidence are implemented.

---

## 1. Goal and non-goals

### Goal

Build a standalone `ledger` service whose state machine owns accounts, holds, order intents and the
in-ledger outbox, and whose durability, ordering and failover come from OpenRaft:

- one Raft group per ledger cell, owning the users/assets/intents in that cell (v1: the whole user
  base; scale-out: one cell per user range, not per user/asset/symbol);
- the leader is the single writer; followers apply the same log;
- every `PlaceIntent`/`CancelIntent`/`AmendIntent`/`SettleFill` is one Raft log entry;
- snapshots bound replay and let learners catch up;
- the PostgreSQL projection is an async read model, not the authority;
- the BFF, clearing and admin tiers remain stateless and HPA-scalable.

### Non-goals

- Multi-region active-active for the same asset.
- Changing the matching engine's balance-agnostic role.
- A shared consensus group between engine and ledger.
- Raft membership autoscaling via HPA (membership is a deliberate operation).
- Replacing the engine's event log or its `client_order_id` dedupe.

---

## 2. Architecture

```text
                       ┌─────────────────────────────────────────┐
  BFF / clearing / API │ stateless clients (HPA)                 │
                       └───────────────┬─────────────────────────┘
                                       │ HTTP/JSON or gRPC, leader-aware
                                       ▼
                       ┌─────────────────────────────────────────┐
                       │ ledger API (stateless Deployment, HPA)  │
                       │ authn/z · forward · query · idempotency │
                       └───────────────┬─────────────────────────┘
                                       │ Raft client / leader redirect
                                       ▼
        ┌──────────────────────────────────────────────────────────────┐
        │ ledger Raft group (StatefulSet, 3 or 5 voters)               │
        │                                                              │
        │ follower ─┐                                                  │
        │ leader ───┼─► OpenRaft log (LogStore) ─► state machine       │
        │ follower ─┘        │                         │               │
        │                    │                         ├─► snapshots   │
        │                    │                         └─► read views  │
        │                    └─► committed stream ─► projector ───────┼─► PostgreSQL
        │                                                              │
        │  engine events ─► leader ingestor ─► SettleFill entries       │
        │  committed outbox ─► dispatcher ─► engine /write              │
        └──────────────────────────────────────────────────────────────┘
```

The ledger Raft group is per **cell**. A cell is one writer/state machine and owns a user range; it
is not one ledger per user and not one per symbol. A fill between users in the same cell is one
atomic entry. A fill between two cells is two idempotent postings, each consuming a pre-trade hold,
with a per-cell clearing account absorbing the counterparty; the projector reconciles the clearing
sub-accounts to zero per asset. The v1 deployment is a single cell; the scale-out axis is a
user-range cell (see `docs/spot/IN_MEMORY_ASSET_MANAGEMENT.md` §5.4.1 and §11.5), not asset or symbol
sharding. The group is fixed-size; HPA applies to the stateless API/BFF/clearing tiers and to
partitioned projectors, not to the voters.

---

## 3. Crate and module layout

Create a new standalone crate (separate from the engine and the order system) so it can be tested
and deployed without Actix or the demo UI:

```text
ledger/
  Cargo.toml
  build.rs                     # tonic/prost codegen for the Raft + ledger API
  proto/
    ledger_raft.proto          # AppendEntries/Vote/PreVote/InstallSnapshot/AppendStream/TransferLeader
    ledger_api.proto           # optional gRPC command/query API
  src/
    lib.rs                     # type config, re-exports
    config.rs                  # CLI/config, data dirs, fsync, read policy
    types.rs                   # LedgerCommand, LedgerResponse, intent states
    wire.rs                    # versioned postcard encode/decode + buffer reuse
    state/
      mod.rs                   # LedgerState: accounts, holds, orders, intents, outbox
      accounts.rs              # double-entry postings
      holds.rs                 # reserve/release/settle
      intents.rs               # PlaceIntent/CancelIntent/AmendIntent
      snapshot.rs              # LedgerSnapshot, encode/decode, state hash
    store/
      log.rs                   # thin wrapper over matchengine_raft::store::LogStore<C>
      state_machine.rs         # RaftStateMachine<LedgerTypeConfig>
    network/
      mod.rs                   # ports, limits, leader redirect
      grpc/
        client.rs              # RaftNetworkV2 + role-specific channels
        server.rs              # tonic service -> Raft API
        pb.rs                  # generated types
        metrics.rs             # transport counters
    api.rs                     # internal gRPC command/query API (implemented)
    client.rs                  # internal gRPC client (implemented)
    forward.rs                 # leader discovery/forwarding (next)
    ingest.rs                  # engine StreamEvents -> settled commands
    dispatch.rs                # outbox -> engine /write -> bind/reject
    project.rs                 # committed log -> PostgreSQL batches
    reconcile.rs               # invariants, engine/DB/custody checks
    bin/
      ledger.rs                # node binary
      ledger_projector.rs      # optional split projector
  benches/
    wire.rs                    # postcard vs JSON command/response microbenchmark
  tests/
    cluster.rs                 # 1/3-voter boot, leader kill, late join, snapshot, place/fill/cancel
    state_machine.rs           # property/model tests
    project.rs                 # projector replay/idempotency
```

If a full crate is too much for the first slice, put the modules under `order_system/src/ledger/`
and extract later. The state machine must not depend on Actix or the engine client.

---

## 4. Type configuration

Use the same OpenRaft 0.10 type-config pattern as MatchEngine:

```rust
use openraft::BasicNode;

openraft::declare_raft_types!(
    pub LedgerTypeConfig:
        D = crate::types::LedgerCommand,
        R = crate::types::LedgerResponse,
        Node = BasicNode,
);

pub type LedgerNodeId = u64;
pub type LedgerRaft = openraft::Raft<LedgerTypeConfig, crate::store::state_machine::LedgerStateMachine>;
pub type LedgerLogStore = matchengine_raft::store::LogStore<LedgerTypeConfig>;
```

`LedgerCommand` is the replicated command (not an HTTP request); `LedgerResponse` is the applied
result (sequence, intent id, postings summary, error). Both must be `serde`/postcard-compatible.

Unlike the engine's `BasicNode.addr` (HTTP address, gRPC derived at `port + 1000`), store the
ledger's Raft **gRPC** address directly. The ledger has no reason to preserve the engine's HTTP/gRPC
port convention.

**Command evolution:** postcard enum variants are positional. Adding/removing a `LedgerCommand`
variant can make an old log entry undecodable. Use a versioned command envelope (or a new enum
variant that carries a versioned payload) before the first production deployment, and treat a
breaking command change as a coordinated cluster migration. Mixed-version log replay is not
supported.

**Dependency pin:** the ledger pins `openraft = "=0.10.2"`, `openraft-rt = "=0.10.2"`,
`openraft-rt-tokio = "=0.10.2"` and `openraft-legacy = { version = "=0.10.2", features = ["serde"] }`.
The runtime and legacy crates must stay on the same release as the core crate; the 0.10.x
sub-crates are not mix-and-match. The engine and order system use the same pins.

---

## 5. Reuse matrix

| MatchEngine piece | Path | Reuse mode | Notes |
|---|---|---|---|
| `openraft` dependency | `match_engine/Cargo.toml` | Copy the exact version pins (`0.10.2`, features `serde`, `type-alias`, plus the matching runtime and legacy crates) | Pin exactly; a migration is deliberate and cluster-wide |
| Type config macro | `src/lib.rs` | Copy/adapt | `LedgerCommand`/`LedgerResponse` |
| `LogStore<C>` | `src/store/log_store.rs` | **Direct dependency** | Generic over `C`; verify the ledger entry meets `Clone + Send + 'static` |
| WAL fsync/async settings | `LogStore::open_with_...`, `StorageConfig` | Adapt | Ledger default `always`; lab override |
| `LogStore` recovery/torn tail | `src/store/log_store.rs` | Reuse directly | The ledger must not implement a second WAL |
| `StateMachineStore` | `src/store/state_machine.rs` | **Pattern only** | Tied to `MatchEngineRequest/Response`; new `LedgerStateMachine` |
| Snapshot temp/fsync/rename | `src/store/state_machine.rs` | Copy pattern | Add a ledger snapshot version and state hash |
| `GrpcNetworkFactory` | `src/network/grpc/client.rs` | **Copy/adapt first** | Genericize over `LedgerTypeConfig`; later extract `raft-kit` |
| `RaftGrpcService` | `src/network/grpc/server.rs` | **Copy/adapt first** | Same RPCs; snapshot staging and validation are ledger-specific |
| `AppendStream`/`PreVote`/`TransferLeader` | proto + client/server | Reuse protocol shape | Keep the same wire semantics and deadlines |
| Role-specific gRPC channels | `src/network/grpc/client.rs` | Reuse | Replication/heartbeat/snapshot isolation |
| `TransportMetrics` | `src/network/grpc/metrics.rs` | Copy/adapt | Same counters; add ledger labels |
| Read policy | `src/network/read_policy.rs` | **Pattern only** | New generic runtime; financial reads default `read_index` |
| `MatchEngineClient` discovery | `src/client.rs` | **Pattern only** | New `LedgerClient`; same no-leader/forward/retry semantics |
| `/init`, `/add-learner`, `/change-membership` | `src/network/api.rs` | Pattern | Ledger bootstrap API |
| Health/metrics | `src/network/health.rs`, `management.rs` | Pattern | Add ledger seq/holds/projector lag |
| Cluster tests | `tests/cluster/*.rs` | Pattern | Port the leader-kill/late-join/snapshot/restart cases |

**Recommendation:** copy/adapt the transport and state-machine snapshot discipline now; extract a
shared `raft-kit` crate only after the ledger is stable. A premature genericization of the engine's
transport couples the two release cycles and risks the matching engine for no immediate gain.

### 5.1 `LogStore` reuse details

`LogStore<C>` is public and generic:

```rust
let log = tokio::task::spawn_blocking(move || {
    LedgerLogStore::open_with_segment_size_fsync_async_wal_and_cap(
        log_dir,
        DEFAULT_SEGMENT_SIZE,
        fsync,              // Some(Duration::ZERO) for always
        false,              // async WAL off for money
        max_append_bytes,
    )
})
.await??;
log.start_fsync_worker()?;
```

It implements `RaftLogStorage<C>` and `RaftLogReader<C>` for any `C: RaftTypeConfig` whose entry is
`Clone + Send + 'static`. The ledger gets the same segmented `MRFT`-style format, CRC/torn-tail
recovery and purge/truncate behavior as the engine. The ledger's `LogStore` directory is
`<data-dir>/<prefix>-<id>/log`; no second WAL.

---

## 6. State machine

### 6.1 Replicated state

`LedgerState` is the same model as the parent design:

```rust
struct LedgerState {
    accounts: HashMap<AccountKey, Amount>,
    holds: HashMap<HoldId, Hold>,
    orders: HashMap<OrderRef, LedgerOrder>,
    intents: HashMap<IntentId, OrderIntent>,
    outbox: BTreeMap<OutboxSeq, OutboxRecord>,
    engine_cursors: HashMap<EngineId, EventCursor>,
    seen_events: LruSet<EventId>,
    applied_seq: u64,
    last_applied_log: Option<LogId<LedgerTypeConfig>>,
    membership: StoredMembership<LedgerTypeConfig>,
    state_hash: [u8; 32],
}
```

Accounts are double-entry: every asset's rows sum to zero. `AccountOwner::User(id)` is a trading
user's available/held bucket; `External` is the outside-world boundary for deposits and withdrawals,
so a negative external balance is the normal offset to user deposits; `Fee` accumulates maker/taker
fees; `Suspense` is reserved for manual reconciliation and is currently unused. The external row is
not a user or counterparty and is never touched by orders, fills, holds or transfers. The console
hides internal rows by default.

### 6.2 `RaftStateMachine` implementation

Implement `openraft::storage::RaftStateMachine<LedgerTypeConfig>`:

- `applied_state()` returns `(last_applied_log, membership)`.
- `apply(entries)` locks the state per entry (not for the whole batch), assigns `ledger_seq`, applies
  the command, appends postings/outbox, updates the engine cursor when the command is a fill, and
  responds to the waiter.
- `get_snapshot_builder()` returns `&mut self` or a builder that captures a consistent snapshot.
- `begin_receiving_snapshot()` returns a staging file/byte buffer.
- `install_snapshot(meta, snapshot)` validates length/CRC/postcard/state hash, writes temp → fsync →
  rename → dir fsync, then replaces the in-memory state.
- `get_current_snapshot()` returns the latest stored snapshot or a freshly built one.

The apply function must be deterministic: no clock, no random, no network, no DB. Time comes from
the command/event. The state hash is over sorted collections.

### 6.3 Snapshot format

```text
magic "MRLGSNAP" | version u32 | length u64 | crc32 u32 |
postcard(LedgerSnapshot {
    last_applied_log, membership,
    accounts, holds, orders, intents, outbox, engine_cursors,
    applied_seq, state_hash
})
```

- `version` starts at 1; any breaking field change bumps it.
- Snapshot install validates before replacing the durable copy.
- Keep the previous snapshot until the new one is durable.
- A learner installs the snapshot over gRPC, then catches up from the log before promotion.

---

## 7. Raft transport

### 7.1 Protocol

Reuse the engine's Raft RPC shape (a separate service/package for the ledger):

```proto
service LedgerRaftService {
  rpc AppendEntries (AppendRequest) returns (AppendResponse);
  rpc Vote (VoteCallRequest) returns (VoteCallResponse);
  rpc PreVote (VoteCallRequest) returns (VoteCallResponse);
  rpc InstallSnapshot (stream SnapshotChunk) returns (SnapshotResponse);
  rpc AppendStream (stream AppendRequest) returns (stream AppendResponse);
  rpc TransferLeader (TransferLeaderCall) returns (TransferLeaderResponse);
}
```

Payloads are `postcard`-encoded OpenRaft types; envelopes are protobuf. Copy the engine's constants:

- 64 MiB max gRPC message;
- 1 MiB HTTP/2 stream window, 4 MiB connection window;
- 5 s keepalive interval, 3 s timeout;
- snapshot chunks from `RPCOption::snapshot_chunk_size`, capped at 8 MiB;
- 256 MiB snapshot cap; the server validates the buffered body before install (a staged CRC file is
  a follow-up).

Implemented: `AppendEntries`, `AppendStream`, `Vote`, `PreVote` and `InstallSnapshot`. The server
drains for 5 s on shutdown and then aborts a lingering `AppendStream`, so a deposed peer cannot hold
the process open. `TransferLeader` remains an admin follow-up.

### 7.2 Network factory

Implemented by `LedgerGrpcNetworkFactory` for `LedgerTypeConfig`:

- three explicit lazy channels per peer: replication, heartbeat, snapshot;
- role-specific profiles so a snapshot cannot head-of-line-block a vote;
- `RaftNetworkV2` implementation with unary append/vote, `stream_append` over `AppendStream`, and
  chunked `full_snapshot` honoring `cancel`;
- snapshot chunks follow `RPCOption::snapshot_chunk_size`, capped at 8 MiB;
- error mapping: tonic `Unavailable` → `RPCError::Unreachable`, `DeadlineExceeded`/soft TTL →
  `Timeout`, other statuses → `Network`.

### 7.3 Server

Implemented by `LedgerRaftGrpcService` against `LedgerRaft`:

- decode the envelope, call `Raft::append_entries`/`vote`/`pre_vote`/`install_snapshot`/
  `stream_append`;
- `AppendStream` feeds `Raft::stream_append`;
- snapshot chunks write to a bounded body with a size cap and are installed through
  `install_full_snapshot`;
- only the ledger's own `LedgerCommand` payloads reach the state machine; transport errors never
  mutate state;
- 64 MiB message limits, 1 MiB stream / 4 MiB connection windows and 5 s keepalive;
- shutdown stops accepting, drains for 5 s, then aborts lingering streams.

### 7.4 Bootstrap and membership

- gRPC `Init`: initialize a fresh cluster with a voter map. A one-node dev cluster uses one voter;
  production uses 3 (or 5). Do not initialize an already-initialized node.
- gRPC `AddLearner`: add a non-voter, wait for snapshot/log catch-up.
- gRPC `ChangeMembership`: promote/demote voters; one change at a time; reject while a previous
  change is in flight.
- gRPC `TransferLeader`: ask the current leader to hand off to a target voter (also triggered from
  the peer transport, `ledger-cli transfer-leader` and the control plane).
- The control plane/operator bootstraps the ledger group per cell, analogous to the engine's
  `/init`/`/add-learner`/`/change-membership` flow.
- Current: the node bootstraps with `--init --members` (idempotent) or `Init`; `ledger-cli` exposes
  all four admin commands. Never use HPA to change membership.

---

## 8. Reads, client and API

### 8.1 Read policy

Every query RPC accepts `min_seq`. A follower waits briefly for its state machine to reach that
sequence; if it cannot, it returns `FailedPrecondition` with the leader hint and the client follows
the leader for that read. `GetAccount` returns the current `seq`, and the client advances a
monotonic watermark from every write (`response.seq + 1`) and account view, then sends it on all
subsequent queries. This is the implemented financial read barrier: it does not require a separate
quorum round and is what the order BFF uses after a write/redirect.

`LedgerReadMode::PreferFollower` lets a client use the configured endpoint (a multi-voter API
Service spreads reads across voters) instead of the cached leader. The BFF opts in and gets
read-your-writes through the watermark; the default remains leader-first. Control-plane reads that
must not observe a just-bound intent as missing (order status and engine-sequence resolution for
cancel/amend) set `leader_only` and follow the leader. A configurable Raft
`read_index`/lease policy is still a throughput optimization, not a correctness gap. Reads without
`min_seq` are local and must not be used for admission.

### 8.2 Client

`LedgerClient` mirrors `MatchEngineClient`:

- the client follows a follower's `leader-id`/`leader-addr` redirect for writes and re-dials the
  leader's API address; a read mode selects the cached leader (default) or a follower-first read
  path. Writes still follow the leader; member-list discovery and the Raft read policy remain open;
- the API server maps the leader's Raft address to its API port in `leader-addr` using
  `--api-port-offset` (`raft_port - offset`; the offset defaults to the local `raft_port - api_port`
  — 1 for Kubernetes 7101→7100, 100 for a same-host 7200→7100 layout; explicit 0 uses the uniform
  API-port fallback), so a client behind a multi-voter API Service can reach the leader pod
  directly;
- typed errors: `Transport`, `Status`, `Wire`, `Decode`; a redirect carries the leader hint;
- `PlaceIntent`/`CancelIntent`/`AmendIntent` always carry the idempotency key; retries are safe;
- a follower API returns `FailedPrecondition` with the leader hint, not a generic 503.

### 8.3 Internal API

The implemented internal API is gRPC:

| RPC | Purpose |
|---|---|
| `Submit(bytes command)` | Encode a `LedgerCommand`, apply through Raft, return a `LedgerResponse` payload |
| `SubmitBatch(bytes[1..=128] commands)` | One `Batch` Raft entry, one response per command in order |
| `GetAccount(uint64 user, uint32 asset)` | Available/held/`seq` as an `AccountView` payload |
| `GetOrder(bytes order_id)` | Order intent + outbox states as an `Option<OrderView>` payload |
| `GetOrderBySequence(uint64 target, uint64 sequence)` | Resolve an engine sequence to the same order view |
| `GetCursor(uint64 target, uint64 engine)` | Last applied engine event as an `Option<EventId>` payload |
| `PendingOutbox(uint32 limit)` | Pending outbox records in dispatch order |
| `AwaitPending(worker, now_ms, limit, targets, wait_ms, min_seq)` | Wait on the applied-sequence watch for a claimable outbox page, then return it |
| `ClaimOutbox(worker, now_ms, lease_ms, limit, targets)` | Replicated write that leases a pending page and returns the claimed records |

The BFF/clearing-facing gRPC routes for `PlaceIntent`, cancel/amend, holds, journal and settlement
batches are the next API slice. The external BFF/UI can keep HTTP/JSON; it translates to the binary
internal API. The Raft gRPC listener is separate and never exposed publicly.

The API can be served by every voter or by a stateless API Deployment; both forward writes to the
leader.

### 8.4 High-performance internal RPC and serialization

The ledger is an internal service, so the hot path is binary end to end:

| Layer | Choice | Why |
|---|---|---|
| Transport | gRPC/HTTP2 via `tonic` | Multiplexing, deadlines, mTLS-ready, already used by the Raft transport |
| Envelope | protobuf + `bytes` payload | One network copy; no JSON field mapping |
| Command payload | version byte + `postcard` | Compact, fast, same encoding as the Raft log/snapshot |
| Raft payload | `postcard`-encoded `LedgerCommand` | Avoids a second schema conversion at the Raft boundary |
| Snapshot | `postcard` + CRC + version | Bounded decode, canonical sorted state |
| Error | compact `LedgerErrorCode` enum | No `String` allocation on the success/failure hot path |
| IDs | `AssetId`/`HoldId`/`ExternalRef` fixed-width | No asset-string allocation per command |
| Hot state | `FxHashMap` | O(1) account/hold lookup; canonical sort only on snapshot/hash |
| Batching | `SubmitBatch` 1..=128 commands (256 weight) per Raft entry; writer group commit | Amortizes Raft commit/fsync and gRPC round trips |
| Buffer reuse | `postcard::to_extend` into a caller-owned `Vec` | No per-request encode allocation |
| Zero-copy receive | `bytes::Bytes`/prost `bytes` | The payload is a slice of the gRPC frame; postcard decodes in place |

The command/response types, `postcard` wire codec, gRPC `bytes` envelope and gRPC `Submit`/
`SubmitBatch`, `GetAccount`, `GetOrder`, `GetOrderBySequence`, `GetCursor`, `PendingOutbox` and
`ClaimOutbox` handlers are implemented. Streaming AppendEntries is implemented; the specific
`SettleBatch`/`ApplyEngineEvents` commands carry batches in one Raft entry.

**Measured wire benchmark** (`cargo bench --bench wire`, Apple silicon, optimized `bench` profile,
2,000,000 iterations per case):

| Operation | postcard | JSON | Improvement |
|---|---:|---:|---:|
| Reserve command size | 33 B | 98 B | 2.97× smaller |
| Command encode | 17.2 ns | 110.6 ns | ~6.4× faster |
| Command decode | 16.5 ns | 243.2 ns | ~14.7× faster |
| Response size | 27 B | 72 B | 2.67× smaller |
| Response encode | 15.0 ns | 146.1 ns | ~9.7× faster |
| Response decode | 15.1 ns | 124.0 ns | ~8.2× faster |

This is a microbenchmark, not end-to-end latency; it excludes gRPC, Raft commit and storage. Its
purpose is to keep serialization off the critical-path budget. The benchmark is in
`ledger/benches/wire.rs` and should run in CI as a regression signal once the thresholds are
stable.

Rules for the hot path:

- Do not use JSON for the internal command/response path. JSON stays at the external BFF/UI edge.
- Do not add `String` fields to `LedgerCommand`/`LedgerResponse`; use interned IDs or error codes.
- Do not encode a command twice (for example protobuf fields then postcard). Use one binary payload.
- Do not allocate a new buffer per request; reuse a `Vec<u8>`/`BytesMut` and check its capacity.
- Batch independent commands; one Raft entry per batch, not per command.
- Keep the apply function free of locks, I/O and allocation growth. Pre-size maps and use `SmallVec`
  for batch/result buffers.
- Read one account under the state-machine lock (`account_view`); never clone the full ledger for a
  query. The gRPC `GetAccount` path does this.
- Keep the Raft transport's `bytes` payload path allocation-light; streaming AppendEntries and
  role-specific channels are implemented, with per-stream transport counters and explicit
  backpressure next.
- Measure before optimizing: `cargo bench --bench wire` for encoding, and a follow-up
  `cargo bench --bench api` for gRPC round trips.

---

## 9. Engine event ingestion and dispatch

### 9.1 Ingest

- One subscription per engine target (`StreamEvents` or the bridge/bus).
- Only the leader proposes `SettleFill`; followers apply through Raft.
- The cursor is part of `LedgerState`, updated in the same applied command as the settlement.
- Dedupe by `(engine_id, log_index, ordinal)`; park out-of-order events; gap → `reconciling`.
- A fill for an unknown order sequence is parked/quarantined, never guessed. Unbound lifecycle
  events (`Rested`, `Triggered`, `Rejected`, `Cancelled`, `Expired`, `Amended`) carry no postings
  and are ignored, so a legacy engine order cannot stall the target.
- A cursor older than the engine's retained window is fatal and never skipped. An unknown fill
  sequence or a fill racing a pending amend (`amend_pending`) is retried for a 5 s grace first,
  because the dispatcher/BFF bind or confirm lands just after the engine write; a normal race
  therefore recovers instead of closing the target. Any fatal page error that remains after the
  grace (unknown fill still unbound, still-pending amend, expired cursor, overflow, invalid event
  or unexpected ledger response) also writes a replicated
  `SetTargetStatus { close_only: true }` gate in the same retry cycle; new
  `PlaceIntent`/`AmendIntent` commands then fail with `target_closed`, while `CancelIntent` still
  works. The gate is retried every 30 s if an operator reopens it before the cause is repaired.
  `ledger-cli close-target/open-target` and the console `target-status` action are the operator
  path. The dispatcher also runs a retention monitor: every `--retention-interval-ms` (default 5 s)
  it compares each ledger cursor with the target engine's `EventsStatus.oldest_event_id` and writes
  the same close-only gate when the cursor is older, covering a stopped ingestor. Prometheus
  scrapes `ledger_targets_close_only`, `ledger_outbox_*` and the ledger alert rules.
  A late bind never auto-clears the latched gate; it opens only through the operator action, and
  the gate/cursor/settled fills survive Lease handoff and snapshot restart. The dispatcher commits
  each coalesced engine `Batch` chunk's binds before sending the next chunk. The ingestor
  deduplicates repeated `ledger ingest stalled` warnings per error class to
  `--stall-log-interval-ms` (default 30 s) with a `suppressed` count and serves its own
  `ledger_ingest_*` retry/grace/close-only/cursor-lag/stall counters on `--status-addr`
  (rendered as `<apiPort+3>`).

### 9.2 Dispatch

- `PlaceIntent`/`CancelIntent`/`AmendIntent` write an outbox record in the same Raft entry.
- The dispatcher asks the ledger leader for a page of pending records (`ClaimOutbox`) and receives
  a short lease per record. The lease is submitted through Raft and persisted in snapshot v7, so a
  leader change or restart cannot hand the same record to a different worker before expiry. A
  stable leader still distributes records across replicas so an HPA does not duplicate engine calls.
- A claimant may renew its own lease; another worker can take a record only after expiry. A
  completed bind/reject/cancel/amend clears the lease. The engine's deterministic
  `intent:<id>`/`cancel:<id>`/`amend:<id>` ids and the ledger's idempotent commands remain the
  correctness barrier if a worker crashes mid-call.
- An amend binds the order identity carried by the engine's `Amended` event, never the amend
  request's own `sequence`: a same-price volume reduction keeps the resting sequence, while a price
  move re-inserts under a new one.
- An application rejection is a `Rejected` event with `error` unset (FOK unfillable, post-only
  crossing, `amend_would_cross`). The dispatcher rejects the submit/amend instead of binding or
  confirming it; the response `error` field alone is not sufficient.
- Unknown result → retry with backoff; never release on timeout.
- A Pending Submit that is at least `--quarantine-after-seqs` (default 100,000) ledger sequences
  behind the applied head first asks the engine for `submission:<intent-key>`. A retained record
  is bound to its original sequence without another engine write; lookup errors stay retryable.
  Only a definite miss is quarantined: the dispatcher writes `QuarantineOutbox`, the order becomes
  `Unknown`, the hold stays reserved and the outbox row is `quarantined`. The engine pins
  submission records for live orders, so this resolves the common crash-between-write-and-bind
  case even after the general window moved on. Terminal records are retained while their entry is
  still in the event window, so the lookup stays valid exactly as long as the terminal event can be
  replayed. A premature quarantine is fail-safe but manual: inspect the engine book,
  then `rebind` the intent to the engine sequence if it exists, or `cancel-intent` to release the
  hold if it does not. The console shows the quarantined row; `/metrics` exposes
  `ledger_outbox_pending`, `ledger_outbox_quarantined` and `ledger_outbox_oldest_lag_seqs`.
- A durable engine client-order-id lookup and an automatic resync/archive remain open; until then,
  the quarantine boundary is fail-closed, not exactly-once across an evicted dedupe key.

---

## 10. PostgreSQL projection

- Phase 1: projector task in each ledger pod; only the leader writes.
- Phase 2: dedicated learner/projector; the checkpoint is independent of leadership.
- Read committed entries after `projected_seq`; apply a batch in one DB transaction with the
  checkpoint; idempotent by `(seq, entry_no)`.
- On leader change, the new projector resumes from `projected_seq`; it never assumes the old leader
  was the only writer.
- Tables: `ledger_journal`, `ledger_entries`, `account_balances`, `holds`, `ledger_orders`,
  `order_intents`, `dispatch_outbox`, `projector_checkpoint`, downstream `outbox`,
  `reconciliation_breaks`.
- The projector never writes ledger state back.

---

## 11. Configuration and deployment

### 11.1 Flags

Ledger node (`cargo run --bin ledger`):

| Flag | Default | Notes |
|---|---|---|
| `--id` | required | Raft node id |
| `--api-addr` | `127.0.0.1:7000` | Ledger API (gRPC) |
| `--raft-addr` | `127.0.0.1:7001` | Raft gRPC (no `+1000` convention) |
| `--data-dir` | `/tmp/matchengine-ledger` | WAL/snapshot root |
| `--instance-prefix` | `ledger` | `<prefix>-<id>` directory |
| `--init` | off | Bootstrap from `--members`; a no-op when the node is already initialized |
| `--members` | this node | `id=raft_addr`, comma separated |
| `--snapshot-logs` | `100000` | log-count snapshot policy |
| `--engine-addr` | unset | CL1 ingestion source (engine HTTP address; gRPC is port + 1000) |
| `--engine-id` / `--target` | `1` / `1` | ingestion idempotency namespace and ledger target |
| `--ingest-page-limit` / `--ingest-idle-ms` | `500` / `250` | CL1 page size and long-poll wait |

Standalone workers:

| Binary | Flags |
|---|---|
| `ingestor` | `--ledger-addr`, `--engine-addr`, `--transport grpc\|http`, `--engine-id`, `--target`, `--page-limit`, `--idle-wait-ms`, `--start-after <log:ord>`, `--start-at-tail` |
| `dispatcher` | `--ledger-addr`, `--engine <target>=<engine-http-addr>=<engine-id>` (repeatable), `--page-limit`, `--poll-ms`, `--batch-max` (1 = per-record, up to 128 per engine `Batch`) |
| `ledger-cli` | `--addr`, then `deposit`, `seed --users <range> --fund ASSET=amount`, `account`, `cursor` |

Every ledger address accepts `host:port` or an `http://` URI, so Kubernetes Service DNS names work.
`--start-at-tail` is the safe bootstrap for a new ledger in front of an engine that already has
history: it seeds the cursor at the current tail instead of replaying events for orders the ledger
never reserved. The tail is read through the selected transport (`MatchEngineApi.EventsStatus` for
gRPC, `GET /events/status` for HTTP), so the default gRPC worker only needs the engine's gRPC port.
A replay that hits an unbound fill still blocks (never skips) by design.

### 11.2 Kubernetes

- Ledger core: **StatefulSet, 3 or 5 replicas**, headless service, one PVC per voter, PDB
  `minAvailable: 2` (3 voters) or `3` (5), pod anti-affinity/topology spread.
- Three voters are the default (one failure); five voters are for a domain that must survive two
  simultaneous voter failures. A 4-voter group (3/4) is not recommended: it tolerates the same one
  failure as 2/3 with a larger write quorum and one more replica.
- Ledger API: currently served by every voter pod (the API listener is in the ledger process), so
  a multi-voter Service is enough and writes redirect to the leader. A separate stateless API
  Deployment/HPA is a future scale-out item. HPA applies to stateless BFF/clearing/ingestor tiers
  only; the core StatefulSet never scales horizontally and membership is explicit and
  operator-driven.
- BFF/clearing/admin: Deployments, HPA as in the parent design.
- Projector: leader task initially; later a dedicated Deployment/learner, one active per partition.
- NetworkPolicy: API only from BFF/clearing/admin; Raft gRPC only between ledger voters; status
  (probe/metrics) only from the node/CNI and monitoring namespace; Postgres from the projector;
  engine gRPC/HTTP from the leader ingestor/dispatcher.

The checked-in lab cell is a `LedgerService` CR (`k8s_control_plane/deploy/ledger-service.yaml`):
three `ledger-ha` voters (API 7100, Raft 7101, status 7102, one `local-path` PVC per voter), one
ingestor per `spec.targets` entry (`--start-at-tail`, pointed at the engine's `<shard>-leader`
Service) and one dispatcher. The operator renders and reconciles the StatefulSet, Services, PDB,
NetworkPolicy and worker Deployments, writes `status` (phase, ready voters, leader/term/seq) and
rolls stale voters one at a time, followers first. The manager exposes
`GET/POST /api/v1/ledger-services`, detail/manifests/scale/upgrade and
`GET /api/v1/images?ledgerService={name}`, with a **ledger** GUI view. The static
`ledger-ha.yaml` is retained as a bootstrap/fallback and must not be applied to a CR-managed cell.
The former single-voter `ledger.yaml` cell has been removed. The image is
`ledger/docker/k8s.Dockerfile` (built from the repository root because the crate path-depends on
`match_engine`).

`k8s_control_plane/deploy/ledger-ha.yaml` is the three-voter production shape on ports
7100/7101/7102:

- a `ledger-ha` StatefulSet with one PVC per voter, `podManagementPolicy: Parallel`, `OnDelete`
  updates and retained PVCs;
- a headless `ledger-ha-headless` Service with `publishNotReadyAddresses: true`, a ClusterIP
  `ledger-ha` API Service, a PDB `minAvailable: 2`, preferred anti-affinity/topology spread and an
  ingress NetworkPolicy for voters, the ledger family, the order BFF and the monitoring namespace;
  the base policy carries no broad node CIDR. The OrbStack-only `ledger-ha-lab.yaml` adds the
  node/pod CIDR for kubelet probes and same-node traffic;
- only ordinal 0 calls `--init`; the other voters start empty and receive the initial membership
  from the leader. Do not wipe an initialized voter's PVC;
- the API Service selects every voter. A follower returns `ForwardToLeader` with the leader's Raft
  host mapped to the leader's API port (`raft_port - --api-port-offset`, defaulting to the local
  `raft_port - api_port`: Kubernetes 7101→7100), and `LedgerClient` re-dials and caches the leader
  pod. This is the leader-aware redirect path; the API Service itself does not need a leader-only
  selector. A `min_seq` read on a follower that is behind returns the same
  `FailedPrecondition`/leader hint, so the client re-reads the leader.
- `--status-addr 0.0.0.0:7102` serves `/health`, `/ready` and `/metrics` over plain HTTP for the
  kubelet probes and Prometheus-style scrapes; no sidecar is required. `/ready` requires a known
  leader and an applied state machine; it deliberately does **not** require the applied index to
  equal the last log index, because that made a voter unready whenever a write was in flight and
  flapped the Service endpoints and the operator's roll gate under load. Reads already carry a
  `min_seq` barrier that waits for local apply or redirects to the leader. `/health` only requires
  the Raft core to be running. `/metrics` exports the Raft term/log/applied/snapshot/leader/voters/state
  plus the state-machine `ledger_seq`, O(1) account-row/hold/order counts, an O(outbox)
  pending/quarantined/oldest-lag scan (status scrapes only) and the active
outbox-lease count. The
  listener is plaintext like the API and stays behind the cell NetworkPolicy.
  `Raft::new` replays the retained log before the listener binds, so the rendered
  voter carries a `/health` startup probe with a 10-minute budget; without it a
  large-WAL restart is killed by the 1 s liveness probe before it can catch up.
- Live OrbStack validation (2026-12-02, `matchengine-ledger:arm64-v5`/`v6`): ordinal 0 bootstrapped the
  3-voter group; the seed through the `ledger-ha` Service redirected to the leader; a rolling
  `OnDelete` restart of all three voters one at a time preserved the account (`BTC 16`, `seq 8`),
  the HTTP probes reported ready, and a direct follower read redirected to the leader. Deleting the
  leader pod earlier recreated it on its PVC and all three voters became Ready; the PDB allowed one
  voluntary disruption. The base NetworkPolicy has no broad node CIDR; the OrbStack lab overlay
  (`ledger-ha-lab.yaml`) allows `192.168.194.0/24` for kubelet probes and same-node traffic, while
  production adds its own node/CNI CIDR only if its CNI evaluates probes against NetworkPolicy.

`k8s_control_plane/deploy/ledger-ha5.yaml` is the five-voter two-failure profile on ports
7200/7201/7202. It uses the same StatefulSet shape with voters 0-4, `minAvailable: 3`, and one
`--members` entry per voter. Live OrbStack validation (2026-12-02): all five voters bootstrapped
with `voters 5` and one leader; the seed through the Service wrote six deposits; `ledger-cli
transfer-leader --id 3` moved leadership from voter 0 to voter 3 with every voter reporting the new
leader, and the next deposit committed and replicated (`BTC 15 -> 16`, `seq 10`). The status probes
were ready on every voter and the PDB allowed two voluntary disruptions. The isolated-leader and
rejoin path is covered deterministically by the 3-voter partition test rather than a live
process-pause drill; a live two-failure window is not claimed. The OrbStack lab now runs only the
3-voter cell (the 5-voter cell was removed after validation to save resources); the
`ledger-ha5.yaml` manifest remains as the optional production two-failure profile.

The remaining #39 work is HPA on the stateless BFF/clearing/ingestor tiers (the ingestor and
dispatcher are singleton workers until #37's claim/lease), a DB-failover drill (blocked on the #38
projector), and the Raft `read_index`/lease throughput policy. Rolling restart is covered by
`rolling_restart_keeps_the_cluster_writable` in `ledger/tests/cluster.rs` and the live `OnDelete`
roll. The correctness read barrier remains the `min_seq` leader redirect above.

The engine side is rendered: an `OrderSystem` target carries `ledgerAddr`/`ledgerTarget`, the
renderer emits both into `targets.json` and rejects a half-set pair, a duplicate target id, a
non-spot product or a disabled `SymbolDeployment`. `spec.requireLedger: true` makes the pair
mandatory on every target, so a newly added symbol cannot bypass enforcement. The ingestor writes
one `EngineTarget` per `LedgerService` target; its `StreamEvents` call follows the current leader
(including on packed and supervisor shards), and the dispatcher follows `ForwardToLeader`, so a
dedicated `<shard>-leader` Service is no longer required. The shard NetworkPolicy admits
`app.kubernetes.io/name: match-ledger` and `match-order-system` to the gRPC listener
(`httpPort + 1000`). `ledgerTarget` must be identical in the CR target, the ingestor's `--target`
and the dispatcher's `--engine` mapping.

The ledger has an optional embedded operational console on `--status-addr` at `/console/`. It shows
node and peer Raft state, accounts, order intents, holds, outbox and ingestion cursors, and exposes
guarded transfer-leader, snapshot, purge-log, rebind and hold-release actions. `consoleHost` renders
an Ingress to a pinned `<name>-console` Service so browser reads stay on one voter; leader-only
actions are forwarded to the current leader. The console is a recovery aid, not a settlement API:
rebind only repairs a lost/moved engine sequence, and release only clears a hold whose engine order
is already gone.

---

## 12. Testing

Port the MatchEngine cluster-test discipline:

| Test | Assertion |
|---|---|
| 1-voter boot | Initialize, `PlaceIntent`, account/hold visible, restart recovers |
| 3-voter boot | Leader elected, all voters apply the same seq/state hash |
| Leader kill | New leader commits; intents/outbox survive; dispatcher resumes; no double settle |
| Dispatch claim | Two dispatcher replicas claim one pending record exactly once; a lease is renewable by its owner and reclaimable by another worker after expiry |
| HA StatefulSet | Three-voter `ledger-ha` boots on OrbStack, rolls one voter at a time with its state preserved, a follower deposit redirects to the leader, and deleting the leader pod reuses its PVC; the five-voter `ledger-ha5` cell bootstraps 5/5 and validates a live leader transfer |
| Late join | Learner installs snapshot, catches up, promotes |
| Snapshot | Install over gRPC, validate CRC/state hash, restart from snapshot + tail |
| Quorum loss | Implemented in `ledger/tests/cluster.rs::quorum_loss_fails_closed_and_recovers`: a leader without a quorum rejects the write (`LeaseExpired`) or times out, and a full-cluster restart recovers and commits |
| Rolling restart | `rolling_restart_keeps_the_cluster_writable` restarts both followers and the leader on their old Raft addresses; a write commits through every window and all voters converge |
| Partition | `partitioned_leader_steps_down_and_rejoins` isolates the leader in both directions; the two followers elect and commit, then the healed leader rejoins as a follower and applies the missed write |
| Log reversion | Implemented in `reverted_uncommitted_tail_is_truncated`: an uncommitted command injected into a stopped voter's WAL loses to the new leader's committed entry at the same index; the stale tail is truncated and never reaches the state machine |
| Read policy | `min_seq` read-your-writes with a follower→leader redirect (implemented); `PreferFollower` queries serve locally and `prefer_follower_reads_serve_local_state_without_the_leader` proves a follower read after the leader and another voter stop; `read_index`/lease Raft reads remain a throughput design item |
| Status | `/health` reports the Raft core, `/ready` requires a leader plus an applied durable tail, `/metrics` exports term/log/applied/leader/voters/state and `ledger_seq`/balance-row/hold/order/outbox/lease counts |
| Restart | WAL replay + snapshot; state hash identical |
| Membership | Add/remove voter/learner; in-flight change rejected; sizing and commands in [`VOTER_SIZING.md`](../VOTER_SIZING.md) |
| Admission | 429/backpressure; in-flight cap |
| Projector | Replay, duplicate batches, leader change, checkpoint recovery |
| Clearing/dispatch | Duplicate fill/intent, HPA handoff, per-target lease |
| Snapshot install | Forced snapshot + purged log; new learner installs and serves the account |
| API | gRPC `Submit`/`SubmitBatch`/`GetAccount` round trip over `bytes`/postcard |
| Property/model | Random commands vs reference double-entry invariants |

Reuse the engine's test harness ideas: unique temp dirs, centralized port ranges, timeout scaling,
kill/restart helpers, snapshot/log inspection, and `cargo test --test cluster`.

Serialization regression: run `cargo bench --bench wire` in `ledger/` and record the postcard/JSON
numbers in the performance doc. The current local baseline is in §8.4; add a CI threshold once
the benchmark is stable.

---

## 13. Implementation slices

### Slice 0 — compiling skeleton

- `ledger/Cargo.toml`, `build.rs`, proto, `LedgerTypeConfig`, `LedgerCommand`, `LedgerResponse`.
- Reuse `LogStore<LedgerTypeConfig>`; one-node `Raft::new`; no HTTP.
- Test: initialize one voter, apply a `Deposit`, read balance, restart.

### Slice 1 — state machine

- Accounts/holds/intents/outbox; `RaftStateMachine`; snapshot v7 (v6/v5/v4 read migration); terminal retention watermark; state hash.
- Property tests for double-entry and hold invariants.

### Slice 2 — transport and cluster

- Implemented: gRPC client/server with bidirectional `AppendStream`, role-specific
  replication/heartbeat/snapshot channels, 3-voter boot, leader kill and learner snapshot install.
- Implemented: membership/bootstrap RPCs (`Init`, `AddLearner`, `ChangeMembership`), `TransferLeader`
  (peer RPC plus admin trigger and `ledger-cli`), the status listener, quorum-loss fail-closed and
  uncommitted-tail reversion tests.

### Slice 3 — API and BFF integration

- Implemented: `PlaceIntent`/`CancelIntent`/`AmendIntent`, bind/reject/expire/confirm/reject,
  `QuarantineOutbox`, `SetTargetStatus`, in-ledger outbox,
  `GetOrder`/`GetOrderBySequence`/`GetCursor`/`PendingOutbox` and a single-node gRPC client.
- Implemented: the trusted-service engine gRPC API, the BFF's gRPC engine/ledger clients,
  ledger-only `PlaceIntent`/bind and cancel/amend intents by default (the inline spot dispatcher
  remains behind `--order-entry inline`); the ledger ingestor applies ordered events, and a
  rejected amend releases its delta.
- Implemented: a standalone `dispatcher` worker that rebuilds the engine order from the intent and
  drains `PendingOutbox` with deterministic engine ids and a replicated claim/lease.
- Implemented: the `202` unknown-outcome response and `GET /demo/api/orders/{intent_id}` status
  polling; a fill that races a pending amend is parked and retried.
- Implemented: `SubmitBatch` (1..=128 commands, one Raft entry, per-command responses) and the
  BFF's one-RPC `/demo/api/orders/batch` reservation and `/demo/api/orders/cancel/batch` routes.
- Implemented: `AwaitPending` on the applied-sequence watch with the dispatcher's
  `--await-pending-ms`, and the ingestor's 10 ms first retry / optional persistent `StreamEvents`.
- Open: per-target network-identity enforcement (mTLS/mesh identity).

### Slice 4 — engine ingestion and clearing

- Implemented: `SettleFill`/`SettleBatch` for both maker and taker, fees/rebates, partial fills and
  event-id dedupe; gRPC `StreamEvents` and JSON `/events` ingestion; a replicated cursor; sequence
  indexing; a 5 s bind grace before an unknown fill sequence becomes fatal; block-and-retry on
  overflowed notional/fees and an expired cursor;
  a fill-time hold shortfall funded from the owner's available balance (an unfunded shortfall still
  blocks); CL1 in-process sink and CL2 ledger-client settlement.
- Implemented: a per-target Kubernetes `Lease` guard and HPA for ingestors. Only the Lease holder
  reads pages and advances the cursor; standby replicas idle and take over after expiry/release.
  The operator renders the ServiceAccount/Role/RoleBinding, one HPA per target Deployment and omits
  `spec.replicas` so the HPA owns the scale.
- Open: a separate clearing policy service and PostgreSQL projector + reconciliation. The outbox
  has a replicated quarantine state; the ingestor has the close-only gate and the durable event
  archive/resync path is `docs/spot/LEDGER_RECOVERY_MATRIX.md`.

### Slice 5 — HA evidence

- Live-validated: three-voter `ledger-ha` StatefulSet, leader pod delete/recreate on its PVC,
  follower-to-leader API redirect, a one-at-a-time `OnDelete` image roll with state preserved, and
  a five-voter `ledger-ha5` cell that bootstraps 5/5 and serves a leader transfer.
- Test-validated: quorum loss fails closed and recovers after a full restart; a stale uncommitted
  WAL tail is truncated when the committed entry wins; `rolling_restart_keeps_the_cluster_writable`
  restarts both followers and the leader on their old Raft addresses with writes in every window;
  `partitioned_leader_steps_down_and_rejoins` isolates the leader in both directions, has the two
  followers elect and commit, then heals the partition and requires the old leader to rejoin as a
  follower and catch up.
- Open: the Raft read policy (`read_index`/lease), and PostgreSQL failover (blocked on the #38
  projector).

---

## 14. Risks and mitigations

| Risk | Mitigation |
|---|---|
| Copying the gRPC transport diverges from the engine | Keep the RPC shape/constants identical; add a shared `raft-kit` extraction after stability |
| OpenRaft 0.10 upgrade churn | Pin the minor; keep transport conversions localized; test upgrade on a branch |
| State-machine non-determinism | No clock/random/network/DB in apply; property/model tests; state hash on every snapshot |
| Command/log compatibility | Versioned command envelope; no mixed-version log replay; coordinate breaking changes with a cluster migration |
| Snapshot incompatibility | Versioned `MRLGSNAP`; reject older unsupported versions; staged validation |
| Leader-local projector loses progress | `projected_seq` in DB; new leader/learner replays from it; idempotent `(seq, entry_no)` |
| Engine dedupe window eviction | Prompt dispatch; live-order submission records pinned; stale submissions auto-bound by lookup; stale-outbox quarantine at 100k ledger sequences with a retained hold; terminal records still bounded |
| Large command/snapshot memory | gRPC limits, chunked snapshot, admission caps, backpressure |
| Raft write latency | Batch commands; group commit; dedicated runtime; 3 voters baseline |
| HPA confusion | HPA only stateless tiers; core fixed; documented in the parent design §11.5 |
| Two ledgers for one asset | One group per cell; v1 owns the whole user base; scale-out by user-range cells, not by asset/symbol; explicit treasury transfers for cross-cell asset moves |
| Cross-cell fill is not one atomic entry | Pre-trade holds, debit/hold-consume before credit, idempotent `(engine_id, log_index, ordinal)`, per-cell clearing accounts and projector reconciliation; internal transfers use pending/confirm |
| A lagging cell loses engine events | Durable event bus or longer retention before many cells; per-cell cursor-lag alert |

---

## 15. Definition of done (first production slice)

- 3-voter ledger group boots, elects a leader, survives a leader kill, and runs a place/fill/cancel
  intent lifecycle across the failover.
- `PlaceIntent` commits to Raft and reserves funds; a restart/replay produces the same state hash.
- A duplicate `PlaceIntent` returns the same intent; a duplicate `SettleFill` posts once.
- Snapshot install to a late learner passes CRC/state-hash validation.
- The BFF can place/cancel/amend through the ledger; no direct engine `/write` path for enforced
  targets.
- The projector keeps up; a leader change resumes from `projected_seq` without a duplicate entry.
- `/health`, `/ready`, `/metrics` expose Raft state, ledger seq and balance-row/hold/order/outbox/lease
  counts; projector lag joins once the PostgreSQL projector exists.
- The cluster tests above pass with `cargo test` and a 3-voter local harness.
