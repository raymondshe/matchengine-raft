# Ledger scaling: durable storage, TiKV and partitioning

Status: design/investigation, 2026-12-03. This document records why the
current in-memory ledger does not scale to large user/asset counts, how TiKV
approaches the same problem, and the migration options and guardrails. The
tracking item is [#43](../TODO.md).

> **Update 2026-12-09:** the decision-oriented design and Archify diagram are in
> [`LEDGER_SCALE_DESIGN.md`](./LEDGER_SCALE_DESIGN.md). It is a shared design for
> the spot and perpetual ledgers: local RocksDB-backed `LedgerStore` under
> OpenRaft, product-scoped user-range cells and the shadow-cell migration
> protocol. The two ledgers keep separate Raft groups and wire/snapshot release
> trains. The design is accepted but implementation is **deferred**; this
> document remains the detailed TiKV and option analysis behind it.

## 1. Problem

`ledger::state::LedgerState` keeps every account row, hold, order intent,
outbox record and ingestion cursor in `FxHashMap`s. A snapshot is produced by
cloning the whole state, building a canonical representation, encoding it with
postcard and writing `snapshot/current.snap`. Startup restores that snapshot
and replays the retained WAL tail.

That is appropriate for the current single-cell demo, but it has three hard
limits:

1. **Footprint.** Accounts are roughly `users × assets × buckets`; order
   intents, holds and outbox records add more rows. A large user base and
   hundreds of assets make the live state much larger than a voter's memory.
2. **Snapshot cost.** Snapshot building currently clones the state twice and
   then builds a canonical copy plus encoded bytes. More frequent snapshots
   reduce replay but can increase peak memory.
3. **Retention.** Terminal order intents and done/dead outbox records are kept
   forever. A snapshot preserves that growth; it does not shrink it.

A 2026-12-03 lab incident made the limit concrete: a sustained order-entry
client generated roughly 210k ledger commands and 90k order intents. The
512 MiB voters OOMed during startup WAL replay, all three entered
`CrashLoopBackOff`, and the pinned console Service returned 503. Raising the
budget to 4 GiB and resetting the disposable cell restored service, but the
underlying scaling problem remains.

## 2. How TiKV handles the same problem

TiKV is a distributed transactional key-value store, not a ledger. Its storage
model is the relevant part:

- **RocksDB on local disk.** Key/value data lives in SST files and memtables;
  the Raft log lives in `raftdb`, the state in `kvdb`. Memory is a block cache
  and write-buffer budget, not the authoritative dataset.
- **Regions.** The key space is split into Regions (96 MiB by default). Each
  Region is a Raft group with its own leader and replicas (three by default).
  Regions split and merge as data grows.
- **PD.** The placement driver schedules Regions and leaders, balances load
  and coordinates membership.
- **MVCC and transactions.** TiKV provides timestamped MVCC and Percolator
  two-phase commit for transactions spanning Regions. A transaction coordinator
  handles locks and commit; TiDB adds SQL, schemas, indexes and a query layer.
- **Snapshots.** A Region snapshot is an SST plus metadata, streamed to a
  learner or follower; there is no full-cluster in-memory serialization.
- **Compaction.** LSM compaction bounds on-disk data and reclaims obsolete
  versions; block cache can be sized independently of total data.

The result is that the dataset can be much larger than RAM. Memory scales with
the hot working set, not the total number of accounts.

TiKV is still a storage substrate. It does not define double-entry accounts,
holds, order intents, idempotency or audit semantics; those remain ledger
logic.

## 3. Current ledger versus a durable design

A durable ledger should separate:

- **Authoritative balances/holds** — durable, transactional, indexed by
  `(user_id, asset_id)` and by asset for aggregates.
- **Open intents/outbox** — hot, but bounded by admission/retention; can be
  cached.
- **History and audit** — append-only, compacted and archived; not required in
  the hot in-memory map.
- **Cursors/idempotency keys** — durable and indexed.

The current `LedgerState` mixes all of these in one in-memory object and one
full snapshot. That is why a load test can grow both memory and replay time.

## 4. Options

### A. Disk-backed state machine under the existing Raft

Keep OpenRaft and replace the in-memory state machine with a local durable
store (RocksDB, or a simpler embedded KV with explicit column families):

- one Raft group per ledger cell;
- account/order/hold/outbox/idempotency column families;
- batched atomic writes per applied command;
- hot account/order caches above the store;
- snapshots as RocksDB checkpoints/SSTs, not full-state postcard copies.

Advantages: preserves the existing command/event model and one consistency
boundary; fastest path from the current code. Limits: one leader per cell;
storage is local; very high write throughput eventually needs more than one
Raft group.

### B. TiKV or TiDB as the system of record

Make the ledger service stateless and use TiKV transactions (or TiDB SQL) for
accounts, holds, intents and idempotency:

- keys such as `account/{user}/{asset}`, `order/{target}/{sequence}`,
  `hold/{id}`, `outbox/{target}/{sequence}`;
- a settlement worker applies engine events in order and writes one
  transaction per fill or batch;
- Region splits and PD handle storage growth;
- TiDB/TiFlash serve history and reconciliation queries.

Do **not** put TiKV underneath the current OpenRaft state machine; that would
create two consensus layers. Either TiKV owns replication and the ledger
service becomes stateless, or the ledger keeps OpenRaft and uses a local
durable state machine.

### C. Hybrid

Keep the matching engine's in-memory order book and hot open-order state, but
put authoritative balances, holds and settlement in a durable transactional
store. The BFF reserves through the ledger service; the engine never becomes
the balance authority. This is the recommended production shape for a
matching venue: low-latency matching in memory, durable clearing in a
transactional database.

## 5. Partitioning and transaction boundaries

Account keys are naturally `(user_id, asset_id)`. A trade touches:

- the buyer and seller (two users), and
- the base and quote assets (two assets).

Depending on the key layout, those rows can be in different TiKV Regions:

- **Key by user** (`user/{id}/asset/{asset}`): one user's assets co-locate, but
  buyer and seller are usually in different Regions.
- **Key by asset** (`asset/{asset}/user/{id}`): the two legs are different
  Regions even for one pair.
- **Key by symbol/pair**: a trade's base and quote legs still span assets, and
  a user's shared asset balance would be fragmented across pair-specific
  ledgers.

A strict double-entry transfer therefore needs a cross-shard transaction
(TiKV/TiDB 2PC) or a settlement coordinator with idempotent debit/credit
batches. Co-locating accounts for a hot pair can reduce 2PC, but it does not
remove the shared-asset problem.

Hot accounts are a separate limit: a market maker's single account is one
Region/leader no matter how many Regions exist. Use batching, sub-accounts or
netting for high-frequency accounts.

## 6. Snapshot and WAL implications

Frequent snapshots are necessary but not sufficient:

- lower `--snapshot-logs` (for example 20k) and add a periodic snapshot timer;
- reduce `build_snapshot_inner` copies before shortening the interval
  aggressively;
- retain enough memory for the snapshot plus the WAL tail;
- snapshot persistence does not reduce the state footprint;
- console reads must not clone the full state on every poll.

With TiKV, snapshots are per-Region SSTs and compaction is part of the storage
engine; there is no whole-ledger postcard snapshot.

## 7. Retention and admission

Regardless of storage engine, a production ledger needs:

- a cap on open orders/holds per user or per target;
- TTL/retention for terminal order intents and done/dead outbox records;
- an archive/export path before pruning;
- backpressure on the BFF and ingestor when the ledger is degraded;
- a clear consistency rule for late engine events after an intent is pruned
  (keep a tombstone or sequence index long enough).

The spot ledger implements the terminal cap (`MAX_TERMINAL_ORDERS`), the done-outbox cap, and a
leader-console bulk rejection for unbound Submit quarantines after an `engineAbsent` confirmation;
bound quarantines remain per-order reconciliation because the engine may still hold the order.

## 8. Migration plan

1. **Guardrails (current cell).** 4 GiB voter limit, snapshot interval 20k,
   periodic snapshot, retention/open-order cap, console allocation-bounded
   reads, and an admission limit for runaway clients.
2. **Disk-backed state machine.** Implement a `LedgerStore` trait and a
   RocksDB-backed implementation under the existing Raft; benchmark 1M
   accounts, 100 assets, snapshots and restart; keep the current in-memory
   implementation for tests.
3. **Partitioning.** Measure a single cell first. If one Raft leader is the
   limit, shard accounts by key range; add 2PC or a settlement coordinator for
   cross-shard transfers.
4. **TiKV/TiDB option.** If horizontal storage/availability is required, move
   the ledger service to TiKV/TiDB, keep the matching engine's Raft, and
   validate 2PC latency, hot accounts, backups and failover.

The current in-memory cell remains valid for the demo and single-symbol
OrbStack lab. It is not the production answer for large user/asset counts.

## 9. Decision

- Short term: keep the current ledger for the demo with the guardrails above.
- Production: use a durable state machine under OpenRaft, or TiKV/TiDB as the
  system of record with a stateless ledger service; never both consensus
  layers.
- Track the work as #43. Related performance work is #41; ledger HA/operations
  is #39; projection/reconciliation is #38.
