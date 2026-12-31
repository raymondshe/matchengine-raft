# Ledger Raft implementation plan

> **Status (2026-12-16): implementation blueprint, landed and now owned by
> [`ledger/README.md`](../../ledger/README.md).** Slices 0–5 are implemented in `ledger/` (wire
> **v6**, snapshot **v7**, v4/v5/v6 snapshots load): state machine, intents/outbox lifecycle, engine
> event ingestion/cursor, batch settlement, gRPC API, Raft transport/cluster, claim/lease
> dispatcher, per-target ingestor Lease/HPA, follower reads, reconcile, archive resync, backup/
> restore and 3/5-voter lab evidence. The order-system BFF defaults to ledger-only mutation for
> targets with a ledger address; [`ENGINE_WRITE_OWNERSHIP.md`](../ENGINE_WRITE_OWNERSHIP.md) records
> the handoff and the dispatcher is the sole engine writer. The current contract, commands, flags,
> read keys, worker usage and release notes live in `ledger/README.md` and `AGENTS.md`; this file
> keeps the architecture decisions, reuse rules, security/migration constraints and remaining open
> slices.

**Date:** 2026-12-01 (condensed 2026-12-16)

**Parent design:** [`IN_MEMORY_ASSET_MANAGEMENT.md`](./IN_MEMORY_ASSET_MANAGEMENT.md)
(scale-out: [`LEDGER_SCALE_DESIGN.md`](../LEDGER_SCALE_DESIGN.md), TODO `#43`; storage analysis:
[`LEDGER_SCALING.md`](../LEDGER_SCALING.md)).

**Decision:** the ledger service is an OpenRaft group (3 voters in production, 1 in development;
5-voter profile available) reusing the MatchEngine's proven Raft patterns and, where possible, its
code. There is no mixed-version log replay or rolling upgrade across incompatible wire/snapshot
versions: upgrade every voter together or stop the group.

## 1. Goal, non-goals and architecture

**Goal:** a standalone ledger service whose state machine owns accounts, holds, order intents and
the in-ledger outbox, with durability/ordering/failover from OpenRaft:

- one Raft group per ledger cell (v1 the whole user base; scale-out by user range, not user/asset/
  symbol);
- leader is the single writer, followers apply the same log;
- every `PlaceIntent`/`CancelIntent`/`AmendIntent`/`SettleFill` is one Raft log entry;
- snapshots bound replay and let late learners catch up;
- the PostgreSQL projection is an async read model, not the authority;
- BFF/clearing/admin tiers are stateless and HPA-scalable; the voter core is fixed.

**Non-goals:** multi-region active-active for one asset; changing the balance-agnostic matching
engine; a shared consensus group between engine and ledger; HPA after Raft membership; replacing
the engine event log or its `client_order_id` dedupe.

```text
BFF / clearing / API (stateless, HPA)
        │ gRPC/HTTP, leader-aware
        ▼
ledger Raft group (StatefulSet, 3 or 5 voters)
  follower ─┐
  leader ───┼─► OpenRaft log (LogStore) ─► LedgerStateMachine ─► snapshots / read views
  follower ─┘        │
                     └─► committed stream ─► projector ─► PostgreSQL
  engine events ─► leader ingestor ─► ApplyEngineEvents/SettleBatch
  committed outbox ─► dispatcher ─► engine /write
```

A cell is one writer/state machine owning a user range. Same-cell fills are one atomic entry;
cross-cell fills use two idempotent postings, each consuming a pre-trade hold, with per-cell
clearing accounts reconciled to zero by the projector. The v1 deployment is a single cell.

## 2. Reuse decisions (MatchEngine → ledger)

| Engine piece | Reuse mode | Notes |
|---|---|---|
| OpenRaft pins (`0.10.2`, serde/type-alias/runtime crates) | Exact pins | Migration is deliberate and cluster-wide; Raft append replies use the native `StreamAppendResult` wire |
| `LogStore<C>` (`src/store/log_store.rs`) | **Direct dependency** | Same segmented WAL, CRC/torn-tail recovery, purge/truncate; no second WAL; ledger dir `<data-dir>/<prefix>-<id>/log` |
| WAL fsync policy | Adapted | Ledger default every append (`Some(Duration::ZERO)`); periodic/no-fsync only lab override with warning |
| State machine/snapshot | Pattern only | New `LedgerStateMachine`, magic `MRLGSNAP`, snapshot version, state hash |
| `GrpcNetworkFactory` / Raft gRPC server | Copy/adapt first | Genericized for ledger type config; same RPC shape, deadlines, role channels |
| `AppendStream`/PreVote/TransferLeader proto | Reuse protocol shape | Separate ledger service/package; snapshot staging/validation ledger-specific |
| Read policy/client | Pattern only | `LedgerClient` with leader hints, retries, `min_seq` barrier, `PreferFollower`; Raft lease/read_index policy remains open |
| Health/metrics/console | Pattern | Ledger seq/hold/order/outbox/lease counts and status listener |
| Cluster tests | Pattern | Leader kill, partition, late join, snapshot/restart, reversion, quorum loss |

**Decision:** copy/adapt transport and snapshot discipline now; extract a shared `raft-kit` only
after stability (premature genericization couples release cycles and risks the engine). Shared
extraction opportunities are also catalogued in [`SHARED_COMPONENTS.md`](../SHARED_COMPONENTS.md).

## 3. State machine and snapshot contract

`LedgerState` holds accounts, holds, orders, intents, outbox, engine cursors, seen events,
`applied_seq`, applied log id, membership and state hash. Accounts are double-entry; every asset
sums to zero. `AccountOwner::User(id)` has available/held buckets; `External` is the outside-world
boundary (negative offset to deposits); `Fee` accumulates maker/taker fees; `Suspense` is reserved
for manual reconciliation. The console hides internal rows by default.

`RaftStateMachine` behavior: `applied_state()` returns last applied log/membership; `apply` locks
per entry (not the whole batch), assigns `ledger_seq`, applies the command, appends postings/outbox,
advances the engine cursor and responds to waiters; snapshot builder captures a consistent state;
`begin_receiving_snapshot`/`install_snapshot` stage, validate length/CRC/postcard/state hash, write
temp→fsync→rename→dir fsync, then swap memory; `get_current_snapshot` returns the latest/newly
built snapshot. Apply is deterministic: no clock/random/network/DB; time comes from the command or
event; state hash is over sorted collections.

Snapshot envelope: `magic "MRLGSNAP" | version u32 | length u64 | crc32 u32 |
postcard(LedgerSnapshot { last_applied_log, membership, accounts, holds, orders, intents, outbox,
engine_cursors, applied_seq, state_hash })`. Version bumps on breaking field changes; current is
v7 (v4/v5/v6 are readable migration formats, including the terminal watermark); keep the previous
snapshot until the new one is durable; a learner validates before promotion.

## 4. Transport, reads, client and API

Raft transport mirrors the engine's RPCs in a separate ledger service/package: unary
`AppendEntries`/`Vote`/`PreVote`, bidirectional `AppendStream` for pipelined replication,
client-streaming chunked `InstallSnapshot`, `TransferLeader`, and role-specific replication/
heartbeat/snapshot channels with tuned HTTP/2 windows/keepalive and soft-TTL deadlines. Errors map
`Unavailable`→unreachable/backoff, deadline→timeout, other statuses→network; Raft rejections travel
as encoded payloads. Admin/membership RPCs (`Init`, `AddLearner`, `ChangeMembership`,
`TransferLeader`) and bootstrap are implemented; follower redirects derive the leader API port
(offset rules and console status-port derivation live in `ledger/README.md`/`AGENTS.md`).

Reads are served from the applied state machine. `LedgerReadMode::PreferFollower` sends reads to
the configured member (multi-voter Service spreads them), carries the client's observed sequence
as `min_seq` and redirects to the leader when the local applied sequence is behind (a
client-side apply barrier, not a quorum read). Local queries include accounts, orders/order-by-
sequence, cursor, outbox/pending, target status and stats. Full `read_index`/lease Raft read
policy remains a throughput-design item; admin reads/writes and `ClaimOutbox` use the leader.
The client caches `leader-addr`/member fallbacks and retries; follower redirect metadata names the
leader's API address. Follower/client behavior and address conventions are documented in
`ledger/README.md`.

The gRPC API uses `bytes`/versioned postcard envelopes (wire v6) with fixed-width ids/amounts,
compact error codes and buffer reuse. Hot-path serialization is measured by `ledger` bench `wire`;
the original 33 B/17 ns encode, 16.5 ns decode for `Reserve` vs JSON 98 B/111 ns/243 ns is a
serialization-only baseline (not end-to-end latency). Current benchmark numbers and response sizes
live in `ledger/README.md`.

### 8.4 High-performance internal RPC and serialization

The internal hot path is binary end-to-end: gRPC/HTTP2 with `bytes` payloads, one versioned
postcard payload shared with Raft log/snapshot, fixed-width `AssetId`/`HoldId`/`ExternalRef`,
compact error codes, `FxHashMap` apply, canonical sorted vectors only for snapshots/state hash,
caller-owned encode buffers and batched commands per Raft entry. Tags: `Submit`/`SubmitBatch`,
`ApplyEngineEvents`/`SettleBatch` and `ClaimOutbox` are the batched entries; `Batch` is the API
submit coalescer/WAL group commit (see `ledger/README.md` for limits/defaults and metrics).

## 5. Engine ingestion and dispatch (implementation decisions)

- **Ingest:** one subscription per engine target (`StreamEvents` or JSON `/events`); only the
  leader proposes `SettleFill`/`ApplyEngineEvents`; followers apply through Raft. Cursor updates in
  the same applied entry; dedupe by `(engine_id, log_index, ordinal)`; out-of-order events are
  parked; gap → reconciling/close-only. A fill for an unknown sequence is parked with a 5 s bind
  grace (dispatcher/amend races) then quarantined/close-only, never guessed. Unbound lifecycle
  events carry no postings and are ignored so legacy orders cannot stall a target; any fatal page
  error after retries writes a replicated `SetTargetStatus { close_only: true }` gate via the same
  cycle (`PlaceIntent`/`AmendIntent` fail `target_closed`, cancels still work; operator reopens;
  gate survives lease handoff/snapshot restart). Dispatcher retention monitor compares cursors with
  engine oldest event, closing stale targets even with a stopped ingestor. Ingestor stall warnings
  are deduplicated per error class to `--stall-log-interval-ms`; status listener exposes retry/
  grace/close-only/cursor-lag/stall metrics and counters. Fill-time hold shortfall is funded from
  owner available (unfunded still blocks); overflowed notional/fees and expired cursors block/
  close, never skip. Archive resync uses `ledger-cli resync`.
- **Dispatch:** intents write outbox records in the same Raft entry. Dispatcher claims a page via
  `ClaimOutbox` with a short replicated lease (snapshot v7), renewable by owner and reclaimable
  after expiry; deterministic engine keys `intent:<id>`/`cancel:<id>`/`amend:<id>` are the
  correctness barrier across worker crashes. An application rejection is a `Rejected` event with
  error unset (FOK/post-only/amend-cross) and rejects the intent rather than binding/confirming;
  unknown outcomes retry with backoff and never release on timeout. Amends bind the identity in the
  engine's `Amended` event (same-price reduction keeps sequence; price move rebinds). `SubmitBatch`
  carries 1..=128 commands in one Raft entry; the BFF batch routes reserve in one ledger batch, one
  engine `Batch`, one ledger bind batch; no-fill items finish/bind-and-finish releasing the hold.
  `AwaitPending` waits on the applied-sequence watch; the dispatcher binds each coalesced engine
  `Batch` chunk before sending the next. Stale pending submits are resolved by querying engine
  `submission:<key>`: a retained record binds without re-writing; only a definite miss after the
  quarantine threshold triggers `QuarantineOutbox` (order `Unknown`, hold retained) with manual
  rebind/cancel-intent recovery. The console shows quarantined rows; metrics expose outbox/lease
  gauges. A durable engine lookup and automatic resync/archive remain partial by design until
  quarantine/rebind clears; see `ledger/README.md` for operator flows and recovery matrix.
- **Clearing modes:** CL1 ledger ingestor applies standard spot fills (default); CL2 a clearing
  client submits `SettleFill`/`SettleBatch` with event-id dedupe. A separate clearing policy service
  remains unimplemented. `SettleBatch`/`ApplyEngineEvents` apply in place with an undo journal of
  touched entries (no full-state clone); terminal/outbox retention caps prune to 100k terminal
  orders with the terminal watermark in snapshot v7; `QuarantineOutbox`/`SetTargetStatus`/
  `ClaimOutbox`/`Batch` are appended wire variants (wire 6 unchanged). The ingestor does not take a
  target's event stream twice; per-target Kubernetes Lease + HPA runs one active consumer.

## 6. PostgreSQL projection (#38a done; #38b–#38e, #39c open)

Decision kept: projector tails committed entries after `projected_seq`, writes batches to
PostgreSQL in one transaction with a checkpoint, idempotent by `(stream, ledger_seq, entry_no)`,
never writes ledger state back. **#38a done (2026-12-31):** `ledger/migrations/0001_initial.sql`
defines the read-model tables (`ledger_journal`, `ledger_entries`, `account_balances`, `holds`,
`ledger_orders`, `order_intents`, `dispatch_outbox`, `projector_checkpoint`, downstream `outbox`,
`reconciliation_breaks`) with exact-decimal `NUMERIC(39,18)` amounts and `NUMERIC(39,0)` ids —
decimal strings only, never float. The state machine captures one row delta per applied sequence
and exposes byte- and entry-bounded `ProjectionFeed` pages; placement-batch rollbacks rewrite the
emitted deltas to the restored rows, and the ledger gRPC server/client share the 64 MiB message
limit. `projector` writes each page plus its checkpoint in a PostgreSQL transaction under a
per-stream advisory lock, re-reads the checkpoint to skip duplicates, rejects conflicting replay
payloads by payload hash, and replaces the stream's current-state tables from a full snapshot when
a checkpoint falls behind the ledger's bounded journal (journal/entry history deliberately stays
append-only with a possible gap up to the snapshot sequence until #38b rebuild). Migration
`0002_history.sql` adds append-only `spot_order_history` and `spot_fills`; the projector captures
per-sequence order-history and fill-leg deltas (including order retention before deletion) so the
BFF `/api/v3/allOrders` and `/api/v3/myTrades` read PostgreSQL when `PROJECTION_DATABASE_URL` is
configured (the retained ledger/engine windows remain the fallback). The perp ledger mirrors this
with its own `perp_projector` and `perp_*` tables for `/fapi/v1/{allOrders,userTrades,income}`.
The quickstart overlay runs one lab PostgreSQL and one projector per spot and perp shard. Phase 1
uses a separate projector worker per cell (no ledger state write-back); lag/health metrics,
journal rebuild/backfill, reconciliation and DB failover remain #38b–#38e/#39c.

## 7. Configuration and deployment decisions (current flags in `ledger/README.md`)

The blueprint's flags became the current binary/worker CLI: ledger node (`--id`, `--api-addr`,
`--raft-addr`, `--data-dir`/`--instance-prefix`, `--init`/`--members`, snapshot/log policy,
`--engine-addr` CL1, engine id/target, page/idle limits); standalone `ingestor` (ledger/engine
addresses, transport `grpc|http`, `--engine-id`, `--target`, page/idle wait, `--start-after`,
`--start-at-tail`, optional persistent stream, `--status-addr`); `dispatcher` (ledger address,
repeatable `--engine <target>=<addr>=<id>`, batch max up to 128, poll/await/retention settings);
`ledger-cli` (deposit/seed/account/cursor/reconcile/resync/close-target/open-target/init/add-
learner/change-membership/transfer-leader/state-digest); `ledger-probe`. Every ledger address
accepts `host:port` or an `http://` URI for DNS Services. `--start-at-tail` is the safe bootstrap
for a new ledger in front of an engine with history (it seeds at the selected transport's tail;
`EventsStatus` via gRPC); a replay hitting an unbound fill still blocks rather than skips. Default
WAL fsync is every append (`--wal-fsync-ms`/`--wal-sync` are lab throughput knobs with a bounded
crash window). Snapshot/log policy defaults and CLI details are authoritative in `ledger/README.md`.

Kubernetes decisions (implemented): 3 or 5-voter StatefulSet, headless Service, per-voter PVC,
PDB (`minAvailable: 2` of 3, 3 of 5), anti-affinity/topology spread, NetworkPolicy permitting only
trusted BFF/worker/observability access, status listener `/health`/`/ready`/`/metrics` plus
read-only `/console/`, scrape annotations, graceful SIGTERM drain; follower writes redirect to the
leader; operator renders `LedgerService` (and perp/options ledger services) with rolling upgrades
one voter at a time or all-together for incompatible releases; roll worker pods off before voter
upgrade for appended wire variants. Lab profiles: `k8s_control_plane/deploy/ledger-ha.yaml` (3
voters + ingestor + dispatcher), `ledger-ha-lab.yaml` (OrbStack node access), optional
`ledger-ha5.yaml` (5 voters). The former single-voter `ledger.yaml` was removed. Key HPA/PDB
rules: never HPA the voter core; stateless BFF/ledger API/clearing tiers scale; projectors
partitioned when extracted. Renderer/operator details are in `k8s_control_plane/README.md`.

## 8. Testing and acceptance evidence

The ledger test suite now covers the blueprint's matrix: one/three/five-voter boot, state-hash
equality, leader kill/failover, dispatch claim/lease exactly-once and renewal, late learner
snapshot install, snapshot/restart/replay, quorum loss fail-closed and recovery, rolling restart
with writes through every window, partition/step-down/rejoin, uncommitted tail truncation,
`min_seq` read barrier and follower-preference reads, status/metrics, membership
add/remove/reject-in-flight, HPA/Lease ingest handoff, duplicate fills/intents, archive resync,
`ledger-probe` zero-sum, backup/restore digest equality, property/reference invariants and gRPC API
round trips. Serialization regression uses `ledger` bench `wire`; hot-path apply/allocations and
1M-account soak numbers are in [`PERFORMANCE.md`](../PERFORMANCE.md) and `ledger/README.md`.
Remaining evidence: live split-brain/projector failover, journal rebuild and full production
DB/reconciliation drills (`#38b`–`#38e`, `#39c`), plus the deferred scale implementation in
`LEDGER_SCALE_DESIGN.md`. #38a projector checkpoint/idempotency, rollback reconciliation, replay
conflicts, bounded feed responses and snapshot resync are covered by ledger unit, PostgreSQL
integration and live quickstart projection evidence.

## 9. Implementation slices — status

- **Slice 0 (skeleton):** `ledger/` crate, `LedgerTypeConfig`, `LogStore` reuse, one-voter node,
  deposit/balance/restart tests — **done**.
- **Slice 1 (state machine):** accounts/holds/intents/outbox, snapshot v7 (v4–v6 migration),
  terminal retention/watermark, state hash, property tests — **done**.
- **Slice 2 (transport/cluster):** gRPC client/server, `AppendStream`, role channels, 3-voter boot,
  leader kill, learner snapshot install, admin/membership/transfer RPCs, status listener, quorum
  loss and reversion tests — **done**.
- **Slice 3 (API/BFF integration):** intents/bind/reject/expire/confirm/quarantine/target gate,
  reads, ordered ingestion, ledger-only BFF by default, standalone dispatcher with replicated
  claim/lease, `202` status polling, amend-race parking, `SubmitBatch`, `AwaitPending`, persistent
  stream/retry — **done** (per-target network identity enforcement remains `#40a`).
- **Slice 4 (ingestion/clearing):** `SettleFill`/`SettleBatch`, fees/rebates/partial fills/event-id
  dedupe, gRPC/JSON ingestion, replicated cursor, sequence indexing, 5 s grace, overflow/expired
  cursor block, shortfall funding, CL1/CL2 paths, per-target Lease/HPA and close-only gate,
  archive/resync, quarantine — **done**; #38a PostgreSQL schema/migrations and projector batch+
  checkpoint **done** (2026-12-31); separate clearing policy service, #38b–#38e projector
  follow-ups and reconciler **open**.
- **Slice 5 (HA evidence):** 3-voter orbstack StatefulSet, leader delete/recreate on PVC,
  follower-to-leader redirect, one-at-a-time image roll, 5-voter bootstrap/leader transfer, rolling
  restart, partition/stepdown/rejoin, stale-tail truncation, quorum-loss recovery — **done**;
  Raft `read_index`/lease policy and PostgreSQL failover **open**.

## 10. Risks and mitigations (kept)

Transport divergence → keep RPC shape/constants identical, extract shared kit after stability;
OpenRaft upgrades → pin exact minor, localized transport conversions; non-determinism → no clock/
random/network/DB in apply, property/model tests, state hash; log compatibility → versioned
envelope, no mixed-version replay, coordinated cluster migration; snapshot incompatibility →
versioned `MRLGSNAP`, reject unsupported versions, staged validation; leader-local projector
progress → `projected_seq` checkpoint/idempotent replay; dedupe window eviction → prompt dispatch,
pinned live submissions, lookup/quarantine with held funds; large command/snapshot memory → gRPC
limits/chunked snapshots/admission/backpressure; Raft latency → batch/group commit/dedicated
runtime/3 voters; HPA confusion → HPA only stateless tiers; two ledgers / cross-cell fills → one
group per cell, holds/clearing/idempotent postings; lagging cell events → durable bus or retention
before many cells. Release train: ledger wire 6/snapshot 7 is not interchangeable with spot engine
or perp/options ledger schemas; roll workers and voters per current README/AGENTS notes.

## 11. Definition of done (first production slice) — status

3-voter boot/failover, `PlaceIntent` commit/reserve/state-hash, duplicate `PlaceIntent`/`SettleFill`
idempotency, snapshot install validation, BFF ledger-only path without direct engine writes,
replicated claim/lease dispatcher, `/health`/`/ready`/`/metrics` with seq/count metrics and
fail-closed close-only behavior are implemented and covered by tests/lab evidence. Projector
#38a schema/migrations and the transactional projector batch/checkpoint are complete (2026-12-31;
unit/PostgreSQL integration, live quickstart PostgreSQL + two spot projectors); journal rebuild,
projector lag/health metrics, reconciliation and database failover remain open (`#38b`–`#38e`,
`#39c`). Production service auth (`#40a`) remains a gate.
