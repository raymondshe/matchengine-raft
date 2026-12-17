# Ledger scale and storage — design decision (#43)

**Status:** design accepted, 2026-12-09. **Implementation is deferred to a later phase.** This
document is the reference design and sizing source for `#43c` (storage engine) and `#43e`
(user-range partitioning); neither slice is implemented. Revisit when a cell reaches 80% of the
published envelope, a storage incident repeats, a product go-live needs more than one cell, or the
roadmap schedules the implementation phase.

**Scope:** a **shared design for the spot and perpetual ledgers**. The storage, cell-routing,
cross-cell settlement and migration contracts are common; the two ledgers keep separate state
schemas, Raft groups, wire/snapshot versions and release trains.

**User-ID sharding and migration companion:** [`LEDGER_USER_SHARDING_DESIGN.md`](./LEDGER_USER_SHARDING_DESIGN.md)
is the unified spot/perpetual/options specification for routing by user ID and migrating user data
between shards: range splits/carves/merges, fenced shadow cutover, per-product state ownership,
cross-shard operations, and wire/rollout gates. It reuses and extends this design; where this
document leaves details open, that document owns them.

**Related:** [`LEDGER_SCALING.md`](./LEDGER_SCALING.md) (earlier investigation),
[`IN_MEMORY_ASSET_MANAGEMENT.md`](./spot/IN_MEMORY_ASSET_MANAGEMENT.md) (condensed design record: D6/D7 cell model),
[`LEDGER_RAFT_IMPLEMENTATION.md`](./spot/LEDGER_RAFT_IMPLEMENTATION.md) (historical blueprint),
[`ledger/README.md`](../ledger/README.md) (current spot ledger contract), [`perp_ledger/README.md`](../perp_ledger/README.md),
[`PERPETUAL_SCALE_AUDIT.md`](./perp/PERPETUAL_SCALE_AUDIT.md) (perp cell sizing), `#38` (projection),
`#41` (ledger performance), `#43d` (1M-account restart/soak, complete).

**Diagram:** [interactive target architecture](./ledger-scale-design.html) · [static SVG](./ledger-scale-design.svg)

[![Ledger scale target architecture](./ledger-scale-design.svg)](./ledger-scale-design.html)

---

## 1. Decision summary

1. **Scale out by contiguous user-range cells, not by user, asset or symbol.** One cell is one
   OpenRaft group with one writer and one failure domain. The first deployment stays one cell; a
   second cell is added only when the measured cell envelope is exceeded.
2. **Use a local disk-backed state machine under the existing OpenRaft group.** Introduce a
   `LedgerStore` boundary and a RocksDB/LSM implementation, with the current in-memory
   `LedgerState` kept as the reference/test implementation. Do **not** put TiKV under OpenRaft.
3. **Keep TiKV/TiDB as a later alternative, not the first target.** Adopt it only if a cell cannot
   fit its local disk, or multi-region/elastic storage becomes a hard requirement. That path makes
   the ledger service stateless and uses TiKV transactions; it is a separate architecture, not a
   storage swap under the current Raft group.
4. **Cross-cell fills use pre-trade holds plus per-cell clearing accounts.** Each cell consumes its
   own user's hold and books its side against a local clearing account. Postings are idempotent by
   engine event id. Do not put per-fill 2PC or a database transaction on the order path.
5. **Migrate ranges with a shadow cell and a replicated cell-map epoch.** Freeze the range, drain
   in-flight intents, export/filter the state, restore the shadow cell, verify the state digest,
   advance the epoch, then unfreeze. No dual writers.

The rest of this document defines the capacity model, the target topology, the `LedgerStore`
contract, the cross-cell contract, the migration procedure and the acceptance gates.

### 1.1 Shared by the spot and perpetual ledgers

This is a **platform-level ledger-cell design, not a spot-only or perp-only design**. The same
storage, routing, cross-cell settlement and migration contract applies to both ledgers:

| Concern | Shared contract | Spot ledger | Perp ledger |
|---|---|---|---|
| Cell unit | One OpenRaft group per contiguous **product + user range** | Accounts, available/held balances, order intents/outbox | Collateral accounts, positions, margin, risk indexes, funding |
| Store | `LedgerStore` + WAL + checkpoints, bounded hot cache | `ledger/` state and wire/snapshot versions | `perp_ledger/` state and wire/snapshot versions |
| Cross-cell | Pre-trade holds + per-cell clearing postings | Base/quote asset legs and fees | USDT collateral, realized PnL and fees |
| Migration | Shadow cell + range export + epoch fencing | Same protocol, spot state digest | Same protocol, perp state digest |
| Release | Independent Raft groups and release trains | Wire 6 / snapshot 7 | Wire/snapshot 8 |

The two ledgers remain **separate Raft groups with separate wire/snapshot versions and release
trains**. A cell belongs to exactly one product: `(product, user_id) → cell`. A user may be in
range A for spot and range B for perp. Spot↔perp collateral movement is the existing bridge, not a
cross-cell fill.

The state engines are product-specific:

- **Spot:** `LedgerState` accounts/holds, `PlaceIntent`/`CancelIntent`/`AmendIntent`, outbox,
  engine cursors, fills and fees. The `#43d` 1M-account fixture is this ledger and is the sizing
  anchor for the account-row budget.
- **Perp:** `PerpState` collateral, positions, margin, per-instrument risk indexes, funding,
  conditionals, liquidation/ADX and the perp outbox. The 1M-position audit and the
  `cargo bench --bench positions` SLO are the perp sizing evidence; do not substitute the spot
  account fixture for a perp position benchmark.

**Rollout rule:** implement and validate one product first (the spot ledger is the smaller schema
and has the #43d fixture), then port the same `LedgerStore`/router/migration contract to
`perp_ledger` behind its own snapshot version. Extract shared code only when the second
implementation proves the seam; never couple the two wire/snapshot release trains.

---

## 2. Why the current cell stops scaling

The current `LedgerState` is a set of `FxHashMap`s; a snapshot clones the state, builds a canonical
vector representation, postcard-encodes it, and writes one `current.snap`. The design is correct
for one cell, but its live footprint and restart cost grow with every account, hold, intent and
outbox record.

The 2026-12-03 lab incident made the limit concrete: ~210k ledger commands and ~90k intents in a
512 MiB voter caused startup WAL replay to OOM, all three voters entered `CrashLoopBackOff`, and
the console returned `503`. A 4 GiB budget restored service; it did not remove the growth curve.

### 2.1 Measured anchor (#43d, 2026-12-09)

The new `ledger/benches/accounts.rs` benchmark built **1,000,000 users, 2,000,001 account rows and
1,000,000 holds** (one asset, one available/held pair per user) and measured:

| Measurement | Result |
|---|---|
| Fixture setup (2M commands) | 313–453 ms |
| Snapshot size | 57,900,982 bytes (55.2 MiB) |
| Snapshot encode + write + fsync | 287–363 ms |
| Restart (read + CRC + decode + validate) | 381.8–420.8 ms |
| 200k `account_view` reads | p50 208 ns, p99 375–459 ns |
| 200k reserve/release writes | p50 208 ns, p99 459–625 ns |
| Peak RSS | 786 MiB setup, 924–927 MiB snapshot, 1,025–1,177 MiB restart/soak |

The apply path is not the bottleneck. The limits are the **live map footprint**, the **full-state
snapshot buffer**, **restart/WAL replay**, and the fact that every one of those scales with the
total dataset rather than the hot working set.

### 2.2 Planning estimate

The fixture is linear in account rows and holds, so a first-order planning estimate is:

```text
live heap       ≈ 0.79 GiB per 1M users / 2M account rows / 1M holds   (one asset)
snapshot        ≈ 55 MiB per 1M users / 2M account rows / 1M holds
restart         ≈ 0.40 s per 1M users / 2M account rows / 1M holds
```

These are **not** per-account promises; allocator retention and asset count change the result.
The important term is `account_rows = users × active_assets × buckets`. A 1M-user, 100-asset cell
is ~200M account rows, so user count alone is the wrong sizing unit.

The #43d fixture is the **spot ledger**. For a perp cell the unit is position/margin/risk state,
not account rows: use the 1M-position audit and the `positions` bench numbers for that budget.
The same cell envelope and 80% split rule apply, with product-specific dimensions.

**Provisional v1 cell envelope (to be validated by a 10M-row benchmark):**

| Dimension | Target |
|---|---:|
| User account rows | ≤ 8,000,000 |
| Holds | ≤ 4,000,000 |
| Snapshot body | ≤ 256 MiB (current gRPC snapshot cap) |
| Live heap (in-memory reference) | ≤ 3.5 GiB |
| Restart | ≤ 5 s |
| Apply p99 | ≤ 5 ms under the production write mix |
| Split threshold | 80% of any dimension |

A cell that reaches 80% is frozen for migration and split into two contiguous user ranges. Disk
storage under `LedgerStore` moves the live set off the heap; it does not remove the need to bound
the cell.

### 2.3 Recommended sizing units

Use **live-heap planning values**, not `size_of`, for capacity; the hash maps, derived indexes and
allocator retention dominate the raw records. The raw sizes are printed from the current build and
are useful only for wire/snapshot estimates.

| Unit | Raw record | Live planning value | Snapshot planning | Basis |
|---|---:|---:|---:|---|
| Spot account row | 40 B (`AccountKey` 24 + `Fixed` 16) | **0.4 KiB** | ~28 B | Two buckets per `(user, asset)` |
| Spot user, one asset + one hold | 2 rows + `Hold` 80 B | **0.8–1.0 KiB** | ~58 B | #43d measured 786 MiB / 1M users |
| Spot hold | 80 B | 0.1–0.2 KiB | included | Map entry overhead |
| Spot order intent | 640 B | 0.7–1.0 KiB | included | Open orders only; prune terminal |
| Perp position | 128 B | **1.0–1.25 KiB** | ~52 B | Map + risk/user indexes + allocator; 1M bench peak ~1.04 GiB |
| Perp account row | 56 B (`AccountKey` 24 + `Buckets` 32) | **0.2–0.3 KiB** | ~30 B | Usually one collateral asset; two buckets |
| Perp order intent | 624 B | 0.7–1.0 KiB | included | Open orders/conditional records add more |

Planning formulas:

```text
spot_live ≈ users × active_assets × 2 × 0.4 KiB
          + holds × 0.15 KiB
          + open_orders × 0.9 KiB
          + outbox/retention/index overhead

perp_live ≈ positions × 1.1 KiB
          + perp_account_rows × 0.25 KiB
          + open_orders × 0.9 KiB
          + conditionals/decisions/risk-index overhead

snapshot ≈ 0.06 KiB per spot user or perp position, plus included orders/state
```

Examples using the recommended values:

| Footprint | Live estimate | Snapshot estimate |
|---|---:|---:|
| 1M spot users, 1 asset, 1M holds | ~0.95 GiB (measured 0.77 GiB) | ~58 MiB (measured 55.2 MiB) |
| 10M spot users, 1 asset, 10M holds | ~9.5 GiB | ~600 MiB |
| 1M perp positions + 1M accounts | ~1.35 GiB (measured bench peak 1.04 GiB) | ~52 MiB |
| 5M perp positions + 5M accounts | ~6.75 GiB | ~250 MiB |

These are first-order **whole-process** budgets, not per-record billing. Peak RSS includes the
benchmark harness, canonical fixture, hash-map growth and allocator retention; with the disk-backed
`LedgerStore`, resident heap should be lower, but the hot cache and derived indexes still consume
memory. Re-measure each product at 10M rows / 1M positions before committing a cell envelope.

---

## 3. Requirements and non-goals

### Requirements

| ID | Requirement |
|---|---|
| S1 | Authoritative balances, holds, intents, outbox and idempotency keys survive crash and leader change. |
| S2 | The dataset may exceed the voter's RAM; memory tracks the hot working set and write buffers. |
| S3 | A restart must not replay the entire history; snapshots bound recovery. |
| S4 | A fill between two users in one cell is one atomic Raft entry. |
| S5 | A fill between two cells is eventually atomic at the clearing layer; no lost or duplicated posting. |
| S6 | Reads never clone the full cell; per-user/per-target indexes and bounded pages. |
| S7 | Retention bounds terminal orders, outbox records and history. |
| S8 | A cell can be split/moved without a second active writer and without changing user balances. |
| S9 | The matching engine stays balance-agnostic; no database transaction on the order path. |
| S10 | The design is testable against the current in-memory reference state digest. |

### Non-goals (this phase)

- Multi-region active-active for the same asset.
- One ledger per user, per asset or per symbol.
- A shared consensus group between engine and ledger.
- Per-fill 2PC or XA between ledger cells.
- A PostgreSQL/DB transaction on the order hot path.
- Raft membership autoscaling through HPA.
- Replacing the engine's event log, dedupe or write ownership.

---

## 4. Target architecture

```text
 BFF / clearing / admin (stateless, HPA)
        │ user_id + idempotency key
        ▼
 range router ── replicated cell map (epoch) ◄── control plane
        │                         │
        │ range A                 │ range B
        ▼                         ▼
 ┌─────────────────────┐   ┌─────────────────────┐
 │ ledger cell A       │   │ ledger cell B       │
 │ OpenRaft 3 voters   │   │ OpenRaft 3 voters   │
 │ leader → LedgerStore│   │ leader → LedgerStore│
 │ WAL + RocksDB + snap│   │ WAL + RocksDB + snap│
 └─────────┬───────────┘   └─────────┬───────────┘
           │ committed log             │
           └──────────────┬────────────┘
                          ▼
                 async projector ──► PostgreSQL read model
                          ▲
 engine event streams ──► settlement coordinator
                          │
                          └─ idempotent postings via range router
```

The diagram is the shared target contract for both products, not the current deployment. The
current lab is one in-memory spot cell plus its separate perp ledger; `projector`, the range
router and the cell map are later slices (#38/#43e). The perp ledger implements the same cell
contract with its own `PerpState` (collateral, positions, margin/risk) inside `LedgerStore`.

### 4.1 Control plane

- The cell map is replicated/versioned state, not a hash computed independently by clients. It maps
  `user_id → cell_id` and carries an **epoch**.
- The router, BFF, ingestor and dispatcher read the map; a write with a stale epoch is rejected or
  forwarded to the current cell. Never let two cells write the same user under different epochs.
- The control plane creates a shadow cell, records migration status, and advances the epoch only
  after the verification gate passes.

### 4.2 Cell

- One OpenRaft group (3 voters in production, 5 for a higher failure budget where warranted).
- One leader/writer; followers apply the same log.
- One `LedgerStore` (disk-backed) per voter, plus a bounded in-memory hot cache.
- Cell identity is stable; a split creates new cell IDs and retires the old range.

### 4.3 Event routing

The engine stream is per symbol and carries `order_sequence`/`counterparty_sequence`, not a user or
cell. The settlement coordinator consumes each engine stream once (not once per cell), resolves
`(target, engine_sequence) → (order_id, cell_id)` from the replicated bind index, records the
completion/reconciliation record, and submits one idempotent posting per owning cell through the
same range router. The router is the single cell-resolution layer for both client writes and
settlement postings; it never needs a per-cell event fan-out.

At one cell this is a no-op filter. At many cells it avoids `symbols × cells` fan-out. A missing
bind waits for the bind grace; an unbound fill after the grace is an alert, not a silent drop.

---

## 5. Storage decision (#43c)

### 5.1 Options

| Option | What it means | Verdict |
|---|---|---|
| A. Current in-memory + full snapshot | Keep `FxHashMap` and one postcard snapshot | Keep for tests/small cells; reject as the large-cell production answer |
| **B. Local disk-backed state machine under OpenRaft** | `LedgerStore` (RocksDB/LSM): column families, atomic write batch per command, checkpoint snapshots, hot cache | **Recommended next step** |
| C. TiKV/TiDB as system of record | Stateless ledger service, TiKV transactions, PD Regions, TiDB SQL | Later option; not a swap under OpenRaft |
| D. Per-user/per-asset/per-symbol ledgers | Shard by identity or instrument | Reject: cross-user/cross-asset atomicity, hot accounts, operational fan-out |
| E. Database transaction per order | PostgreSQL synchronous write on placement | Reject: latency and a new failure domain on the hot path |

### 5.2 Decision 43c-1 — adopt `LedgerStore` with a RocksDB backend

- Introduce a `LedgerStore` trait in `ledger` with:
  - `apply(command) -> response` (atomic batch; sequence increment in the same write);
  - point reads and bounded indexed pages;
  - `snapshot() -> SnapshotHandle` and `restore(handle)`;
  - `state_digest()` and `validate()`.
- Keep `InMemoryLedger` as the reference implementation and test oracle. Every store
  implementation must produce the same state digest for the same command stream.
- RocksDB column families (names illustrative):
  `accounts`, `holds`, `orders`, `client_keys`, `outbox`, `outbox_leases`,
  `sequence_orders`, `engine_cursors`, `idempotency`, `meta`.
- One applied command is one atomic write batch plus the sequence update. The group-commit policy
  is the same as the current WAL: acknowledge after the batch is durable.
- Hot accounts/orders live in a bounded cache. The cache is not the authority; the store is.
- Snapshots are RocksDB checkpoints/SSTs plus a manifest, not a full postcard body. A snapshot is
  streamed as files/chunks, not one 256 MiB postcard allocation. The install path validates the
  manifest, checksums and state digest before activation.
- Retention/archive is part of the store contract: terminal orders, done/dead outbox records and
  old idempotency keys are pruned under caps; an archive/projection path receives them first.

The trait is a **shared contract, not a shared ledger**. `ledger` and `perp_ledger` each own their
store implementation and snapshot version. A shared crate is allowed only after both implementations
exist and the API proves stable; extracting prematurely would couple their release trains.

### 5.3 Why not TiKV now

- TiKV would replace OpenRaft, not sit underneath it: two consensus layers would be an
  unacceptable operational and correctness burden.
- The first target is a single-region venue whose cell fits local disk and whose writer is one
  leader. RocksDB preserves the existing command/event model, ordering and outbox saga.
- TiKV/TiDB becomes attractive when one of these is true:
  - the cell cannot fit its local disk or a single host's IOPS;
  - multi-region/elastic storage or independent Region failure domains are required;
  - the operator wants SQL/TiFlash for history/reconciliation and accepts a stateless ledger
    service with TiKV transactions.
- If adopted, the ledger service becomes stateless and TiKV owns replication; cross-cell transfers
  use TiKV 2PC or a settlement coordinator. This is a separate migration, not #43c's first step.

### 5.4 Snapshot and recovery policy

- Snapshot after a log-count threshold **and** a time/byte threshold; never one policy alone.
- Keep the WAL tail needed for a fast follower catch-up; snapshot install must be idempotent and
  crash-safe.
- Restart gate: open the latest snapshot, replay the tail, run full validation, then serve.
- Recovery metrics: snapshot bytes, encode time, install time, WAL replay entries/time, heap and
  block-cache usage.

---

## 6. Partitioning decision (#43e)

### 6.1 Options

| Key | What is co-located | Cross-shard cost | Verdict |
|---|---|---|---|
| Per user | one user's assets | almost every fill is cross-shard | Reject |
| Per asset | one asset's users | a trade's base/quote legs split; user balance fragmented | Reject |
| Per symbol | one pair's users | shared quote balance fragments across symbols | Reject |
| **Per contiguous user range** | all assets of a user range | cross-cell fills are two self-funding postings; internal transfers need a coordinator | **Recommended** |
| Per region | geography | cross-region latency/consistency | Later only with a regulatory/custody boundary |

### 6.2 Decision 43e-1 — contiguous user-range cells

- Start with one cell for the whole user base.
- Split a cell when it crosses 80% of the cell envelope in §2.2.
- A cell owns a contiguous, explicitly stored **product + user range**. Do not use an unqualified
  hash: a stored map is required for hot-user moves, migration and audit. Spot and perp have
  separate cell maps, because they have separate Raft groups and wire/snapshot versions.
- The BFF/order system already has user-range shards (`OrderSystem.spec.shards`); pair each shard
  with one ledger cell per product where possible. The mapping remains explicit and versioned.
- A user belongs to exactly one cell per product at an epoch. Moving a user is a range migration,
  not a per-request recalculation. A spot cell and a perp cell can own different ranges for the
  same user.

### 6.3 Cross-cell fill contract

1. Both sides place a pre-trade hold in their own cell before the engine sees the order
   (`PlaceIntent` + outbox).
2. The engine produces one ordered fill. The settlement coordinator resolves the taker and maker.
3. The coordinator submits each side through the range router; the owning cell consumes its local
   hold and posts its side against a per-cell, per-asset **clearing account**. Each posting is
   idempotent by `(engine_id, log_index, ordinal)`.
4. A completion record ties the two postings to the fill. The projector asserts
   `Σ user balances + clearing = 0` per asset across cells.
5. A cell that is down catches up from the engine stream; its users cannot spend the held funds in
   the meantime. A missing posting alerts and blocks risk-increasing entry for the affected order;
   it is not silently netted.
6. **Internal transfers between users in different cells** are the only true cross-cell transfer.
   Defer them to an explicit coordinator/clearing transfer; do not pretend they are free.

At 10 cells, roughly 90% of random fills are cross-cell, so this is the hot path, not an edge case.
The design must measure cross-cell posting latency and clearing-account exposure before enabling
many cells.

### 6.4 Cell-map and routing rules

- Cell map: `epoch`, `ranges: [{cell, from_user, to_user, status}]`.
- Router: cache by epoch; on a stale epoch, refresh once, then forward/reject.
- Writes carry the target epoch; the cell rejects a write for a user outside its range or for a
  stale epoch.
- Reads may use a bounded staleness rule, but a post-write read must use the new epoch.
- The dispatcher/bind index records the cell on every bind so the ingestor can route fills without
  guessing.

---

## 7. Shadow-cell migration

This is the #43e cutover/rollback drill and applies to **both the spot and perp ledgers**, one
product at a time. It applies to a move and to a split; a split exports two filtered target ranges.
Migrate a spot range and a perp range independently; never place the same user's two product cells
behind one shared Raft group.

### 7.1 Prepare

1. Select a contiguous range and a target cell ID; record the source/target map epoch.
2. Create the shadow cell's Raft group (3 voters) and its storage.
3. Export a canonical snapshot of the range from the source (filtered by user range for a split).
4. Restore it into the shadow cell; validate zero-sum, holds, sequence and state digest.

### 7.2 Freeze and drain

5. Advance the map to `migrating` for the range; the BFF rejects new risk-increasing orders and the
   source cell enters close-only for that range. Cancels and safe releases remain allowed.
6. Stop/complete the source dispatcher's in-flight outbox records; reconcile the engine orders for
   the range. An open engine order that cannot be settled before cutover blocks the migration.
7. Wait for the source cell's applied sequence and the shadow cell's restored sequence to agree.

### 7.3 Cutover

8. Take a final snapshot/tail or replay the remaining source log into the shadow cell.
9. Compare state digest, account/hold counts and per-user samples. A mismatch aborts and reverts
   the map to the source; the shadow cell is deleted.
10. Advance the cell map epoch; the router, BFF, dispatcher and ingestor refresh. The shadow cell
    becomes `active`; the source becomes `read-only`.
11. Unfreeze the range; resume placement. New writes go only to the target.

### 7.4 Rollback and cleanup

- **Before the first post-cutover write:** revert the epoch to the source, unfreeze, delete the
  shadow cell. This is the safe rollback window.
- **After writes on the target:** do not silently flip back. Run a reverse migration or restore the
  source from a new snapshot; the source's read-only state is not allowed to diverge.
- Keep the source snapshot/WAL and the cutover audit record for a retention window; prune only
  after the target has served the range and the projector has reconciled the clearing accounts.

### 7.5 Invariants during migration

- At most one active writer per user range.
- The cell map epoch is monotonic; a stale write is rejected.
- Every posting/fill is idempotent and reconcilable after a crash.
- No user balance or hold changes during the freeze except explicit cancels/releases/settlements
  that are applied to both source and target (or drained before the final snapshot).
- The projector never sees two active ranges for the same user at the same epoch.

---

## 8. Failure and reconciliation model

| Failure | Behavior |
|---|---|
| Voter crash | OpenRaft quorum continues; the restarted voter catches up from WAL/snapshot. |
| Leader crash | New leader applies the same log; the store's atomic batch/sequence prevents duplicate settlement. |
| Cell down | Its users cannot spend held funds; postings queue/retry; risk-increasing entry is blocked for affected orders. |
| Cross-cell posting lost | Completion record remains incomplete; the router retries from the engine stream; alert and block close-only/risk entry until reconciled. |
| Projector lag | Trading continues; the projector catches up from the committed log; lag/backpressure alerts. |
| Migration crash | Resume from the recorded phase; the shadow cell is not active until the epoch commits. A pre-cutover crash reverts to the source. |
| Snapshot install failure | Validate before activation; keep the previous snapshot/current state; retry or fall back to the source. |
| Cell map split-brain | Epoch fencing and a single control-plane writer; a stale router refreshes or fails closed. |

Reconciliation layers:

1. **Cell invariant:** per-asset zero-sum, non-negative user available/held, holds equal remaining.
2. **Cross-cell clearing:** `Σ user balances + clearing = 0` per asset per epoch.
3. **Engine:** open orders/holds vs the engine's open orders.
4. **Projection:** projector checkpoint vs ledger sequence; rebuild from the journal on mismatch.

---

## 9. Implementation plan and acceptance gates

**Phase 0 is complete. Phases 1–4 are deferred; this is the plan for a later phase, not current
work.** The current cell remains in-memory and within the measured envelope.

### Phase 0 — design (this document)

- Record the two decisions above.
- Add the target architecture diagram and the migration procedure.
- Gate: review signs off on RocksDB-first, user-range cells, and the cross-cell contract.

### Phase 1 — `LedgerStore` and RocksDB (#43c), shared contract

- Add the trait and an in-memory reference implementation; keep the existing `LedgerState` as the
  oracle.
- Add the RocksDB implementation with atomic batches, column families, block-cache/write-buffer
  limits and checkpoint snapshots.
- Land it in `ledger` first (the #43d account fixture), then port the same contract to
  `perp_ledger` with a 1M-position/margin fixture. Each product keeps its own snapshot version and
  release train.
- Gate: identical state digests on randomized command traces; crash/restart after every command
  boundary; snapshot install/rollback; 10M account-row (spot) and 1M-position (perp) benchmarks
  with memory, snapshot and restart numbers recorded.
- Gate: no full-state clone in snapshot/read paths; bounded reads for accounts/holds/outbox and
  positions/margin/risk.

### Phase 2 — range router and two cells (#43e), per product

- Add a replicated cell map and epoch fencing **per product** (spot and perp maps are separate).
- Add the sequence→cell bind index and the cross-cell posting/completion record; route by
  `(product, user_id)`. The existing spot↔perp bridge remains the only cross-product transfer.
- Gate: a two-cell lab per product with a 90% cross-cell fill mix; no lost/duplicate postings after
  a leader kill; clearing zero-sum; p99 posting latency recorded.
- Gate: single-cell performance is not regressed by the router on the same-cell path.

### Phase 3 — shadow migration, per product

- Add range-filtered export, shadow-cell restore, freeze/drain/cutover/rollback to `ledger` and
  `perp_ledger` independently.
- Gate (spot): move one range and split one range; restart at every phase; verify balances, holds,
  orders, outbox and digest; project clearing zero-sum before and after.
- Gate (perp): repeat with collateral, positions, margin/risk, funding and conditional state.
- Gate: rollback before first write and a reverse migration after writes, per product.

### Phase 4 — multi-asset and TiKV decision

- Re-run the 1M/10M benchmarks with 100 assets (row count is the unit, not users).
- Decide whether RocksDB/local disk remains sufficient or TiKV/TiDB is required; record go/no-go
  with measured IOPS, snapshot, restart and multi-region requirements.

### Explicit non-goals for the first implementation

- No cross-region active-active.
- No per-fill 2PC between cells.
- No database transaction on `PlaceIntent`/`SettleBatch`.
- No silent netting of incomplete cross-cell postings.
- No dual writers during migration.

---

## 10. Open questions

1. **RocksDB crate and license.** `rocksdb` (C++ build) vs an embedded Rust LSM; the build and
   static-link cost must be measured on Linux and macOS.
2. **Snapshot transport.** SST file streaming vs a single chunked body; the current 256 MiB gRPC
   cap must be revisited.
3. **Cell-map authority.** CRD/control-plane state vs a replicated map in the ledger; the epoch
   fencing contract must be identical in the router, BFF and ingestor.
4. **Cross-cell clearing exposure.** A per-cell/per-asset clearing limit and alert threshold before
   enabling many cells.
5. **Cross-cell internal transfers.** Defer, or design a coordinator/2PC with an explicit
   user-facing latency budget.
6. **100-asset row budget.** The measured 1M fixture is one asset; the next benchmark must include
   the asset multiplier.
7. **TiKV trigger.** The exact storage/IOPS/region thresholds that make the second architecture
   cheaper than adding cells.
8. **Shared-code boundary.** Keep the `LedgerStore` contract duplicated in `ledger` and
   `perp_ledger` until both implementations and snapshot versions are proven; define the extraction
   criteria for a shared crate without coupling their releases.

---

## 11. References

- [`LEDGER_SCALING.md`](./LEDGER_SCALING.md) — TiKV/Region/MVCC analysis and earlier migration
  options.
- [`IN_MEMORY_ASSET_MANAGEMENT.md`](./spot/IN_MEMORY_ASSET_MANAGEMENT.md) — D6 one writer per cell, D7
  user-range cells, holds and clearing accounts.
- [`PERPETUAL_SCALE_AUDIT.md`](./perp/PERPETUAL_SCALE_AUDIT.md) — the sequence→cell router, cross-cell
  fill completeness and per-cell capacity lessons.
- [`LEDGER_RAFT_IMPLEMENTATION.md`](./spot/LEDGER_RAFT_IMPLEMENTATION.md) — historical Raft, WAL,
  snapshot, ingestor and dispatcher blueprint (current contract: [`ledger/README.md`](../ledger/README.md)).
- [`PERFORMANCE.md`](./PERFORMANCE.md#ledger-1m-account-restart-and-soak-43d) — #43d measurements.
