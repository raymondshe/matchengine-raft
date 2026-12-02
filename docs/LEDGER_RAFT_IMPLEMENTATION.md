# Ledger Raft implementation plan

**Status:** implementation blueprint; slices 0–4 are implemented in `ledger/` (one-node state machine, order intents/outbox and lifecycle, engine event ingestion and cursor, batch settlement, gRPC API, three-voter Raft transport and snapshot install). The order-system BFF now uses gRPC and can enforce spot intents inline; a standalone `dispatcher` drains committed intents, while dispatcher claim/lease, the clearing policy service and projector remain.

**Date:** 2026-12-01

**Parent design:** [`IN_MEMORY_ASSET_MANAGEMENT.md`](./IN_MEMORY_ASSET_MANAGEMENT.md)

**Decision:** the ledger service is an OpenRaft group (3 voters in production, 1 in development), reusing the MatchEngine's proven Raft patterns and, where possible, its code.

**Implemented:** `ledger/` has `LedgerTypeConfig`, fixed-width command/response fields (the command
enum is `Clone`; batch commands carry one `Vec`), a double-entry `LedgerState` with `FxHashMap`
apply and canonical snapshots, a `RaftStateMachine` with persistent snapshots, direct reuse of
`matchengine_raft::store::LogStore`, a one-node Raft harness, a `bytes`/postcard gRPC ledger API, a
gRPC Raft transport (unary AppendEntries/Vote/PreVote and chunked InstallSnapshot), a node binary, a
three-voter leader-kill test, a three-voter place/fill/cancel acceptance test and a late-learner
snapshot-install test. It also has `PlaceIntent`
(reserve + intent + outbox in one entry), scoped idempotency, cancel/amend with delta reserve and
confirmation, `SettleFill`/`SettleBatch` for both sides with fees, fill dedupe and a randomized
lifecycle invariant test. The engine ingestor reads gRPC `StreamEvents` or JSON `/events` in log
order, stores the cursor in the same Raft entry as the postings, blocks on unknown sequences or
unavailable exact fields, and supports CL1 in-process or CL2 clearing-side submission.
The dispatcher claim/lease, clearing policy service, PostgreSQL projector and role-specific/streaming
transport optimizations are the next slices.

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
user-range cell (see `docs/IN_MEMORY_ASSET_MANAGEMENT.md` §5.4.1 and §11.5), not asset or symbol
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

**Dependency pin:** the ledger pins `openraft = "=0.10.0"`, `openraft-rt = "=0.10.0"` and
`openraft-rt-tokio = "=0.10.0"`. A caret dependency resolves the runtime crates to 0.10.2, whose
`watch` API is incompatible with OpenRaft 0.10.0. The engine's lockfile already has 0.10.0; the
ledger's standalone workspace needs the explicit pins.

---

## 5. Reuse matrix

| MatchEngine piece | Path | Reuse mode | Notes |
|---|---|---|---|
| `openraft` dependency | `match_engine/Cargo.toml` | Copy the version pin (`0.10.0`, features `serde`, `type-alias`) | Keep the minor pinned; migration to 0.11 is deliberate |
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
- 256 MiB snapshot cap, staged file with running CRC.

### 7.2 Network factory

Copy `GrpcNetworkFactory` and parameterize it over `LedgerTypeConfig`:

- three explicit channels per peer: replication, heartbeat, snapshot;
- role-specific profiles so a snapshot cannot head-of-line-block a vote;
- `RaftNetworkV2` implementation with unary append/vote, `stream_append` over `AppendStream`, and
  chunked `full_snapshot` honoring `cancel`;
- error mapping: tonic `Unavailable` → `RPCError::Unreachable`, `DeadlineExceeded`/soft TTL →
  `Timeout`, other statuses → `Network`.

### 7.3 Server

Copy `RaftGrpcService` and bind it to `LedgerRaft`:

- decode the envelope, call `Raft::append_entries`/`vote`/`pre_vote`/`install_snapshot`/
  `stream_append`/`transfer_leader`;
- `AppendStream` feeds `Raft::stream_append`;
- snapshot chunks write to `snapshot-staging-*` with a running CRC and size cap;
- only the ledger's own `LedgerCommand` payloads reach the state machine; transport errors never
  mutate state;
- fail-fast: a dropped gRPC server task stops the node and returns an error (same as the engine).

### 7.4 Bootstrap and membership

- `POST /init`: initialize a fresh cluster with a voter map. A one-node dev cluster uses one voter;
  production uses 3 (or 5). Do not initialize an already-initialized node.
- `POST /add-learner`: add a non-voter, wait for snapshot/log catch-up.
- `POST /change-membership`: promote/demote voters; one change at a time; reject while a previous
  change is in flight.
- The control plane/operator bootstraps the ledger group per cell, analogous to the engine's
  `/init`/`/add-learner`/`/change-membership` flow.
- Never use HPA to change membership.

---

## 8. Reads, client and API

### 8.1 Read policy

`LedgerReadPolicy` supports:

- `read_index` (default for financial reads): a fresh quorum round; safest when clocks are not
  bounded.
- `local_lease`/`lease`: lower latency, requires bounded clock drift; use only with a clock
  discipline/SLA.
- `/read`-style local reads: non-financial debug only; never for admission.

`GetAccount` returns `seq`; a caller can pass `min_seq` to require read-your-writes. A follower
that cannot serve the required seq redirects to the leader.

### 8.2 Client

`LedgerClient` mirrors `MatchEngineClient`:

- the current client connects to one node and surfaces `leader-id`/`leader-addr` metadata on a
  redirect; member-list discovery and automatic re-dial are the next client slice;
- typed errors: `Transport`, `Status`, `Wire`, `Decode`; a redirect carries the leader hint;
- `PlaceIntent`/`CancelIntent`/`AmendIntent` always carry the idempotency key; retries are safe;
- a follower API returns `FailedPrecondition` with the leader hint, not a generic 503.

### 8.3 Internal API

The implemented internal API is gRPC:

| RPC | Purpose |
|---|---|
| `Submit(bytes command)` | Encode a `LedgerCommand`, apply through Raft, return a `LedgerResponse` payload |
| `GetAccount(uint64 user, uint32 asset)` | Available/held/`seq` as an `AccountView` payload |
| `GetOrder(bytes order_id)` | Order intent + outbox states as an `Option<OrderView>` payload |
| `GetOrderBySequence(uint64 target, uint64 sequence)` | Resolve an engine sequence to the same order view |
| `GetCursor(uint64 target, uint64 engine)` | Last applied engine event as an `Option<EventId>` payload |
| `PendingOutbox(uint32 limit)` | Pending outbox records in dispatch order |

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
| Batching | `SubmitBatch` up to 128/1024 commands per Raft entry | Amortizes Raft commit/fsync and gRPC round trips |
| Buffer reuse | `postcard::to_extend` into a caller-owned `Vec` | No per-request encode allocation |
| Zero-copy receive | `bytes::Bytes`/prost `bytes` | The payload is a slice of the gRPC frame; postcard decodes in place |

The command/response types, `postcard` wire codec, gRPC `bytes` envelope and gRPC `Submit`/
`GetAccount`, `GetOrder`, `GetOrderBySequence`, `GetCursor` and `PendingOutbox` handlers are
implemented. A generic `SubmitBatch` envelope and streaming AppendEntries are next; the specific
`SettleBatch`/`ApplyEngineEvents` commands already carry batches in one Raft entry.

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
  role-specific channels are the next transport optimization.
- Measure before optimizing: `cargo bench --bench wire` for encoding, and a follow-up
  `cargo bench --bench api` for gRPC round trips.

---

## 9. Engine event ingestion and dispatch

### 9.1 Ingest

- One subscription per engine target (`StreamEvents` or the bridge/bus).
- Only the leader proposes `SettleFill`; followers apply through Raft.
- The cursor is part of `LedgerState`, updated in the same applied command as the settlement.
- Dedupe by `(engine_id, log_index, ordinal)`; park out-of-order events; gap → `reconciling`.
- A fill for an unknown order sequence is parked/quarantined, never guessed.

### 9.2 Dispatch

- `PlaceIntent`/`CancelIntent`/`AmendIntent` write an outbox record in the same Raft entry.
- The dispatcher reads committed outbox records, claims one with a short lease, calls the engine
  `/write` with the original client key, then appends `BindOrder`/`RejectOrder`.
- Unknown result → retry with backoff; never release on timeout.
- The engine dedupe window caveat from the parent design applies; alert/quarantine before a stuck
  intent can outlive it.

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
| `dispatcher` | `--ledger-addr`, `--engine <target>=<engine-http-addr>=<engine-id>` (repeatable), `--page-limit`, `--poll-ms` |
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
- Ledger API: Deployment, HPA (CPU/RPS), PDB.
- BFF/clearing/admin: Deployments, HPA as in the parent design.
- Projector: leader task initially; later a dedicated Deployment/learner, one active per partition.
- NetworkPolicy: API only from BFF/clearing/admin; Raft gRPC only between ledger voters; Postgres
  from the projector; engine gRPC/HTTP from the leader ingestor/dispatcher.
- No HPA on the StatefulSet. Membership changes are explicit and operator-driven.

The checked-in lab slice is `k8s_control_plane/deploy/ledger.yaml`: one `ledger` Deployment
(`--id 1 --init`, API 7000, Raft 7001, `local-path` PVC, `Recreate`), one `ledger-ingestor`
(`--start-at-tail`, pointed at the engine's `<shard>-leader` Service) and one `ledger-dispatcher`.
It is deliberately outside the CRD renderer: v1 is a single cell, and the ledger is not a
`matching.io` workload. The image is `ledger/docker/k8s.Dockerfile` (built from the repository root
because the crate path-depends on `match_engine`).

The engine side is rendered: an `OrderSystem` target carries `ledgerAddr`/`ledgerTarget`, the
renderer emits both into `targets.json` and rejects a half-set pair, a duplicate target id or a
non-spot product; `<shard>-leader` Services expose the gRPC listener (`httpPort + 1000`) so the
ingestor and dispatcher reach the current leader without leader discovery; and the shard
NetworkPolicy admits `app.kubernetes.io/name: match-ledger` and `match-order-system` to that
listener. `ledgerTarget` must be identical in the CR target, the ingestor's `--target` and the
dispatcher's `--engine` mapping.

---

## 12. Testing

Port the MatchEngine cluster-test discipline:

| Test | Assertion |
|---|---|
| 1-voter boot | Initialize, `PlaceIntent`, account/hold visible, restart recovers |
| 3-voter boot | Leader elected, all voters apply the same seq/state hash |
| Leader kill | New leader commits; intents/outbox survive; dispatcher resumes; no double settle |
| Late join | Learner installs snapshot, catches up, promotes |
| Snapshot | Install over gRPC, validate CRC/state hash, restart from snapshot + tail |
| Quorum loss | Writes fail closed; no split-brain writes; recovery when quorum returns |
| Log reversion | A reverted follower is repaired by snapshot/reversion; committed state wins |
| Read policy | `read_index`/lease/follower redirect; `min_seq` read-your-writes |
| Restart | WAL replay + snapshot; state hash identical |
| Membership | Add/remove voter/learner; in-flight change rejected |
| Admission | 429/backpressure; in-flight cap |
| Projector | Replay, duplicate batches, leader change, checkpoint recovery |
| Clearing/dispatch | Duplicate fill/intent, HPA handoff, per-target lease |
| Snapshot install | Forced snapshot + purged log; new learner installs and serves the account |
| API | gRPC `Submit`/`GetAccount` round trip over `bytes`/postcard |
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

- Accounts/holds/intents/outbox; `RaftStateMachine`; snapshot v4; state hash.
- Property tests for double-entry and hold invariants.

### Slice 2 — transport and cluster

- Adapt gRPC client/server; 3-voter boot; `/init`, `/add-learner`, `/change-membership`.
- Leader kill/late join/snapshot tests.

### Slice 3 — API and BFF integration

- Implemented: `PlaceIntent`/`CancelIntent`/`AmendIntent`, bind/reject/expire/confirm/reject,
  in-ledger outbox, `GetOrder`/`GetOrderBySequence`/`GetCursor`/`PendingOutbox` and a single-node
  gRPC client.
- Implemented: the trusted-service engine gRPC API, the BFF's gRPC engine/ledger clients, a
  feature-gated inline spot dispatcher, `PlaceIntent`/bind and cancel/amend intents; the ledger
  ingestor applies ordered events, and a rejected amend releases its delta.
- Implemented: a standalone `dispatcher` worker that rebuilds the engine order from the intent and
  drains `PendingOutbox` with deterministic engine ids.
- Implemented: the `202` unknown-outcome response and `GET /demo/api/orders/{intent_id}` status
  polling; a fill that races a pending amend is parked and retried.
- Open: dispatcher claim/lease and per-target network-identity enforcement.

### Slice 4 — engine ingestion and clearing

- Implemented: `SettleFill`/`SettleBatch` for both maker and taker, fees/rebates, partial fills and
  event-id dedupe; gRPC `StreamEvents` and JSON `/events` ingestion; a replicated cursor; sequence
  indexing; block-and-retry on unknown fill sequences, overflowed notional/fees and an expired cursor;
  CL1 in-process sink and CL2 ledger-client settlement.
- Open: a separate clearing policy service, an explicit quarantine/dead-letter store (the current
  worker blocks and retries the same page), and PostgreSQL projector + reconciliation.

### Slice 5 — HA evidence

- Quorum loss, rolling restart, partition, log reversion, read-policy fallback, DB failover.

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
| Engine dedupe window eviction | Prompt dispatch; alert/quarantine; durable/time-based engine dedupe follow-up |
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
- `/health`, `/ready`, `/metrics` expose Raft state, ledger seq, hold count and projection lag.
- The cluster tests above pass with `cargo test` and a 3-voter local harness.
