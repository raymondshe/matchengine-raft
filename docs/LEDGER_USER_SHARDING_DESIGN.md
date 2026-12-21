# Ledger user-ID sharding and user-data migration — design

**Status:** revised design proposal, 2026-12-19, after the adversarial review in
[`LEDGER_USER_SHARDING_DEBATE.md`](./LEDGER_USER_SHARDING_DEBATE.md) and the second review in §11.
No full implementation is landed. A static two-shard spot/perp slice (spot `ApplySpotPostings`/`AccountOwner::Clearing` with wire v7/snapshot v9, perp cross-cell postings, user-range API guards, spot/perp routers, BFF and bridge shard routing, and the quickstart two-shard deployment — live in `match-quickstart` with two shards each for spot and perp) is implemented; the replicated catalog, `ShardConfig`/`RouteStamp` fencing, migration protocol, router control group/journal, posting receipts and options sharding remain open. The review verdict is **directionally right, not sign-off ready**:
this revision keeps the user-range/cell architecture, adds the **sharded but stateless,
HPA-scaled order-system BFF** design (§3.6, §6.11, §6.12, §7), records the debate's P0/P1
corrections inline and in §10, and incorporates the second-review enhancements E1–E14 in §11. The
in-tree debate ends at R12 with `<!-- PART3 -->`; later debate sections (including its proposed §10
edits) were not present in the tree and are not cited or invented here. This document extends the
accepted [`LEDGER_SCALE_DESIGN.md`](./LEDGER_SCALE_DESIGN.md) (`#43`, implementation deferred) with
a single, complete contract for **routing by user ID and migrating user data between ledger
shards/cells** across the **spot**, **perpetual** and **options** ledgers, plus the order-system
BFF tier that fronts them. It reuses the `#43` storage/cell decision, the perp D11/D21 router and
posting model, and the existing per-product state machines; it does not couple their wire/snapshot
release trains. An overview diagram is in
[`LEDGER_USER_SHARDING_ARCHITECTURE.html`](./LEDGER_USER_SHARDING_ARCHITECTURE.html).

**Related:** [`LEDGER_USER_SHARDING_DEBATE.md`](./LEDGER_USER_SHARDING_DEBATE.md),
[`LEDGER_SCALE_DESIGN.md`](./LEDGER_SCALE_DESIGN.md),
[`LEDGER_SCALING.md`](./LEDGER_SCALING.md),
[`GATEWAY_ROUTING.md`](./GATEWAY_ROUTING.md),
[`spot/IN_MEMORY_ASSET_MANAGEMENT.md`](./spot/IN_MEMORY_ASSET_MANAGEMENT.md),
[`spot/LEDGER_RAFT_IMPLEMENTATION.md`](./spot/LEDGER_RAFT_IMPLEMENTATION.md),
[`perp/PERPETUAL_DESIGN.md`](./perp/PERPETUAL_DESIGN.md),
[`perp/PERPETUAL_SCALE_AUDIT.md`](./perp/PERPETUAL_SCALE_AUDIT.md),
[`perp/LIQUIDATION_AND_FUNDING.md`](./perp/LIQUIDATION_AND_FUNDING.md),
[`options/OPTIONS_SYSTEM_DESIGN.md`](./options/OPTIONS_SYSTEM_DESIGN.md),
[`options/OPTIONS_MARGIN_AND_LEVERAGE.md`](./options/OPTIONS_MARGIN_AND_LEVERAGE.md),
[`ENGINE_WRITE_OWNERSHIP.md`](./ENGINE_WRITE_OWNERSHIP.md),
[`LEDGER_SCALE_DESIGN.md#7-shadow-cell-migration`](./LEDGER_SCALE_DESIGN.md#7-shadow-cell-migration),
current contracts in [`ledger/README.md`](../ledger/README.md),
[`perp_ledger/README.md`](../perp_ledger/README.md) and
[`options_ledger/README.md`](../options_ledger/README.md).

---

## 1. Decision summary

1. **Shard each product ledger family by a stored, contiguous user-ID range.** The map is explicit
   and versioned, not a pure hash. A shard (cell) is one OpenRaft group, one state machine, one
   writer and one failure domain. A shard normally owns one contiguous range; after a carve-out it
   may own a small set of non-overlapping ranges (coalesced when adjacent).
2. **A ledger family is the solvency/routing boundary.** Spot has one family per spot ledger
   (all spot assets and symbols that share a user's balances). Perp has one family per
   `PerpLedgerService` (all perp markets sharing collateral). Options has one family per underlying
   (`OptionLedgerService`). A user may be in different ranges for spot, perp and each options
   family. There is no cross-product shard group; spot↔perp/options movement remains the
   collateral bridge.
3. **A replicated catalog owns `shard_id`, `generation`, ranges, `catalog_epoch` and per-range
   `range_epoch`.** Each shard also stores its own replicated shard configuration (owned ranges,
   role, fence epochs) so the Raft state machine — not only a stateless router — rejects a write
   for a user it no longer owns or for a stale range epoch. Clients and workers carry a route stamp
   `{family, shard, generation, range_epoch}`.
4. **Classify state explicitly before migrating it.** Only **user-scoped state** moves. Reference
   configuration (instruments, contracts, policies, risk/mark checkpoints), target gates and
   target-level cursors live on every shard and are synchronized by deterministic broadcast
   commands. Mutable family-wide pools (insurance) are split into **per-shard sub-ledgers** plus a
   stateless family coordinator/rebalancer; per-shard clearing accounts reconcile globally in the
   projector. No balance is independently mutated on two shards.
5. **Migration uses a shadow shard/range and fenced cutover, never two active writers.** The
   default drain policy blocks new risk for the range, cancels working orders, lets existing fills
   and cancels settle, and waits until the range has no open orders, pending outbox/quarantine,
   active leases, pending bridge transfers or in-progress risk/funding/expiry work. The source is
   then replicated-fenced at epoch `E+1`; a chunked, resumable export is staged and atomically
   committed on the target (with deterministic sequence resequencing), verified by logical state
   digest, activated at `E+1`, and only then published in the catalog. The source is released
   after a retention window.
6. **Cross-shard fills are the hot path once there are several shards.** One router consumes each
   engine target stream once, resolves every engine sequence through the shards' replicated
   binding logs, applies same-shard fills atomically, and splits cross-shard fills into one
   idempotent posting per owning shard against per-shard clearing accounts. Spot and options gain
   posting commands analogous to perp's existing `ApplyPerpPostings`. A missing posting blocks
   risk-increasing entry for the affected order/user first and escalates to target close-only only
   on a systemic invariant breach; reopen requires verified completion or an explicit compensating
   posting (§6.4, R3). A small replicated **per-family router control group** owns per-target
   ingest cursors and the durable `FillCompletion` journal, and each receiving shard keeps a
   readable `PostingReceipt`; the projector is an asynchronous read model only (§6.4, R2/R6).
   Downstream shards apply pages from the journal without mandatory empty cursor writes, so one
   slow/down shard does not stall the whole target stream (R6/R7).
7. **Operations that genuinely touch several users/shards use deterministic coordinators and
   idempotent sagas, not 2PC.** User-to-user transfers use reserve→send→receive→complete through
   clearing, with a verifiable source `Sent` receipt validated against the catalog generation
   (never "trust the coordinator", R1). Funding and option expiry are broadcast with a fixed
   epoch/index/price and execute per shard. Perp liquidation/ADL has a prepare/activate auction
   coordinator across shards, with local-shard fallback and idempotent clawback/insurance claims.
   The spot↔risk bridge routes each leg through the user's spot shard and a pinned escrow shard.
8. **Sequences are per shard.** `min_seq` read-your-writes barriers are scoped to
   `{shard, generation, range_epoch}`; a raw sequence is never compared across shards. Imported
   history is deterministically resequenced into a target sequence block, and clients refresh the
   barrier after cutover. Cross-shard history/wallet reads carry per-section route stamps and
   never merge epochs silently (§6.12).
9. **This is a new product release train per ledger, not a shared crate change.** All new commands
   are appended variants; any existing command whose payload semantics change (for example bridge
   backing observation) gets an appended successor variant or is explicitly listed as a
   stop-the-family breaking change; snapshot fields are appended/defaulted; each ledger bumps its
   own wire/snapshot version. There is no mixed-version Raft group, no rolling one voter across
   incompatible releases, and no downgrade after the first upgraded write or split. The sharding
   feature is gated off in single-shard deployments until the catalog, P0 fixes and migration
   drills pass.
10. **The order-system BFF is sharded too, but remains stateless and HPA-scaled per shard.** A
    BFF shard is a routing/deployment/scale scope over a contiguous user-ID range, **not** a
    state-owning cell: each shard renders interchangeable Actix replicas behind a Service with its
    own Deployment/PDB/HPA (the current single-Deployment mode remains the single-shard default).
    An authenticated edge/gateway resolves `user_id → BFF shard` from a versioned BFF catalog (no
    client-selected shard URL and no `409 user_shard`); any replica in the shard — and, as a
    stateless fallback, any ready replica in another BFF shard — can serve any user. No user state,
    ownership lease or sticky session lives in the BFF: pending intents/outbox stay durable in the
    owning ledger shard, listen keys use the shared NATS JetStream KV store in multi-replica and
    sharded mode, private streams reconnect to any replica with cursor backfill or
    `RESYNC`+`SNAPSHOT`, and caches, event watchers and asset pollers are per-pod ephemeral
    (§3.6, §6.11). Cross-shard order/trade/exercise/wallet reads aggregate with bounded fan-out,
    route-stamped cursors and per-shard barriers (§6.12). Rollout, rollback, fencing, readiness
    and SLO rules are in §5.3/§7.1/§7.3/§8.
11. **BFF sharding never weakens ledger fencing.** The ledger state machine's `ShardConfig` and
    `RouteStamp` remain the safety authority; a stale BFF catalog or edge route receives
    `WrongShard`/`StaleEpoch` (refresh catalog once, retry with the same client idempotency key) or
    `RangeMigrating` (retryable 503/423 with `Retry-After`). Inline BFF engine writes
    (`--order-entry inline`) are forbidden in sharded mode. BFF shard range changes and rollback
    are stateless routing/Deployment changes with no data migration; ledger range migrations keep
    the shadow/fence/activation protocol.
12. **Reference observations are epoch-and-digest fenced.** Every family-wide reference broadcast
    (`SetMarkCheckpoint`, `BeginFundingSweep`, `SetRiskCheckpoint`, `SetContractStatus`,
    `SettleExpiryBatch`, bridge backing) carries a monotonic `reference_epoch` and a canonical
    payload digest. A shard accepts only the next epoch (or an identical retry), rejects a lower
    epoch (`StaleReference`) and rejects the same epoch with a different digest
    (`ReferenceConflict`); the projector/console compares digests across shards. A lease-fenced
    coordinator is the only writer; a missed broadcast leaves the shard stale and blocks dependent
    risk, never silently divergent.
13. **Family backup, shard retirement and shortfall accounting are explicit protocols.** A family
    backup is taken at a journal barrier (per-shard `(seq, journal_cursor)` recorded and the
    journal segment retained) so cross-shard fills/transfers are not half-backed-up. An empty shard
    is decommissioned only after clearing is zero, insurance is swept by receipt-proofed paired
    transfers, and fee/external/bad-debt balances are reconciled. A shortfall that cannot be
    collected is booked to an explicit internal `BadDebt`/claim account (negative internal balance
    allowed), never to a user balance; the projector sums claims globally.
14. **Public JSON encodes every u64 as a decimal string.** Catalog/API/WS JSON carries user IDs,
    sequence numbers, epochs and 18-scale amounts as decimal strings (never JavaScript numbers),
    with contract tests; Rust serde helpers do the conversion. This applies to range bounds,
    `RouteStamp`, cursors, status URLs and migration manifests.

---

## 2. Goals, non-goals, terminology, invariants and assumptions

### 2.1 Goals

| ID | Goal |
|---|---|
| G1 | Route every user-scoped request to exactly one owning shard per product family, with explicit versioned catalog and fencing. |
| G2 | Move a contiguous sub-range (split), merge ranges, or carve out a single/hot user from one shard to another without losing or duplicating balances, holds, orders, positions, dedupe keys or history. |
| G3 | Keep every shard's double-entry books locally zero-sum and prove the global invariant (`Σ user + internal accounts`) with the projector after every cross-shard operation. |
| G4 | Preserve the existing order lifecycle: hold before engine write, deterministic engine keys, outbox/lease dispatch, ordered event ingestion, amend/fill ordering, quarantine, target close-only. |
| G5 | Provide one coherent routing/migration contract for spot, perpetual and options while keeping separate Raft groups, schemas, wire/snapshot versions and releases. |
| G6 | Make migration crash-safe at every phase, bounded and observable, with a safe pre-activation rollback and an explicit reverse migration after writes. |
| G7 | Specify the operator API/CLI, metrics, alerts, rollout and fault-injection gates required before enabling more than one shard. |
| G8 | Keep the order-system BFF sharded alongside the ledger/user-range cells while preserving stateless, horizontally HPA-scalable replicas: edge/catalog routing by authenticated user, interchangeable pods, no ownership lease, reconnectable private streams, shared listen-key/revocation store, and ephemeral per-pod caches/watchers. |
| G9 | Serve order/trade/exercise/wallet history coherently across shards/product families: route-scoped single-shard reads where possible, bounded cross-shard fan-out with deterministic merge and route-stamped cursors, per-section barriers, and explicit stale-cursor/resync semantics after migration. |
| G10 | Make BFF shard rollout/rollback, pod loss, HPA scale-down and catalog staleness operationally safe without moving user state into the BFF. |

### 2.2 Non-goals

- Multi-region active-active for the same asset or user; cross-region user migration is a later
  data-residency project.
- Per-user, per-asset or per-symbol ledgers. The engine remains one single-symbol Raft group per
  target (or a supervisor-packed set of independent single-symbol groups); the ledger never owns
  matching state.
- A shared consensus group between engine and ledger, or between spot/perp/options ledgers.
- Per-fill 2PC/XA or a synchronous database transaction on the order path.
- Unified cross-product/portfolio margin (D19), cross-underlying options margin, or accepting spot
  or perp positions as options collateral. Those would require a new solvency boundary/family.
- Mixed wire/snapshot versions within one Raft group, or rolling a single voter across an
  incompatible release.
- Live migration of **open engine orders** in v1: a range move drains (cancels) its working orders
  so the engine has no live order owned by a moved user at cutover. A warm open-order handoff is a
  documented later option (§8.5 O5).
- HPA scaling of voter ReplicaSets. HPA applies only to stateless routers/BFFs/workers, including
  each stateless order-system BFF shard.
- Sticky BFF sessions, per-user BFF ownership leases, or user/session state migration in the BFF
  tier. BFF shards are routing/deployment/scale scopes, not state-owning cells.
- Reintroducing manually selected client shard URLs or `409 user_shard` rejections. Edge/catalog
  routing preserves the single-base-host, any-replica-serves-any-user behavior of
  [`GATEWAY_ROUTING.md`](./GATEWAY_ROUTING.md) §G.
- Inline BFF engine writes (`--order-entry inline`) on sharded targets; the ledger-only 202 handoff
  is the only write path in sharded mode.

### 2.3 Terminology

| Term | Meaning |
|---|---|
| **Product / family** | `spot`, `perp`, `options`. A family (`family_id`) is an independent ledger deployment and release train: one spot ledger family, one `PerpLedgerService`, or one options family for an underlying. All state in a user's solvency equation for that family is co-located. |
| **Shard / cell** | One OpenRaft group, state machine, WAL, snapshot and writer for a family. Existing D21 fields named `cell: u32` are the same value as `shard_id`; new fields use `shard_id`/`generation` and retain `cell` aliases where a wire variant already exists. |
| **Range** | Half-open user interval `[from_user, to_user)`. Ranges are disjoint, sorted, and cover every non-pinned user ID in the family. A shard owns one or more ranges. |
| **Catalog** | Replicated/versioned directory of `family → {shards, ranges, migrations, catalog_epoch}`. Owned by the control plane and cached by every router/worker/BFF. |
| **Shard configuration** | The ledger-replicated record inside each shard's state: `{family_id, shard_id, generation, owned_ranges, catalog_epoch, role, fence_epochs, pending_imports}`. The state machine enforces it. |
| **`catalog_epoch`** | Monotonic family-wide version incremented on any catalog change. Responses and admin status name it. |
| **`range_epoch`** | Monotonic epoch per range ownership lineage. A command carries the range epoch the client resolved; a fenced/old shard rejects a stale epoch, a target accepts at/after activation. |
| **`generation`** | Monotonic identity of a shard's data/Raft incarnation. A shard ID is never reused with old data under a new generation without wiping/archiving it. |
| **Route stamp** | `RouteStamp { family_id, shard_id, generation, range_epoch }` (and optional `catalog_epoch`) carried with user-scoped requests and replicated on mutations. Safety authority is the ledger `ShardConfig`, never the BFF. |
| **BFF shard / cell** | A stateless order-system deployment scope over a contiguous user range: one Deployment/Service/PDB/HPA (per-shard), interchangeable Actix replicas with the same target list and catalog; no durable user/session state and no ownership lease. Proposed sharded mode renders one per BFF shard; single-shard mode is the current whole-system default. |
| **BFF route stamp** | `BffRouteStamp { bff_shard, bff_generation, bff_catalog_epoch }` resolved by the edge/gateway from the BFF catalog; used for edge routing, cache keys, logs and drain notifications. It is a routing hint, not a ledger safety fence. |
| **BFF catalog / edge** | Versioned control-plane map `user_id → BFF shard` (ranges, generation, Service/Ingress route, HPA policy, revision) plus per-family ledger catalogs cached by BFF pods. The authenticated edge (#40a gateway or L7) resolves user → BFF shard; the BFF resolves each product's `RouteStamp` against the owning family catalog. |
| **History cursor** | Opaque pagination cursor carrying `{family, shard_id, generation, range_epoch, seq/keyset, catalog_epoch}` (and merged-section metadata for cross-product reads). A cursor from a superseded route fails explicitly (`stale_cursor`/resync) instead of being replayed against another shard. |
| **User-scoped state** | Rows keyed by or owned by a `UserId` (accounts, holds, orders, positions, client keys, outbox, dedupe/bindings) that move with the user. |
| **Reference/shared state** | Family configuration and deterministic observations (instruments/contracts, risk policies/checkpoints, mark/funding index, target gates) replicated to all shards. |
| **Pool sub-ledger** | A per-shard internal account (e.g. `Insurance(pool)`), whose family-wide logical balance is the sum of shard balances and which is rebalanced by idempotent transfers. |
| **Router** | Stateless worker (lease-elected per target) that consumes an engine event stream once, resolves sequence→shard bindings, and applies same-shard events or splits cross-shard postings. Proposed: a small replicated **per-family router control group** owns per-target cursors and the durable completion journal; shard workers apply journaled pages per shard without mandatory empty cursor writes (R2/R6/R7). |
| **Binding** | Replicated `(target, engine_sequence) → (order_id, user, shard_id, generation, binding_seq)` record used by the router; perp already stores `RouterBinding`/`bindings_page`. |
| **Posting** | One shard's side of an engine event, idempotent by `(engine_id, log_index, ordinal)` plus local order/role. |
| **Posting receipt** | Readable replicated per-shard record `PostingReceipt { fill_key/role, source_event, applied_seq }` (implied by cursor + seen dedupe, made queryable) that lets repair/reopen prove a side applied; complements the router control-group `FillCompletion` record (R2). |
| **Completion record** | Durable record in the replicated router control group (not a non-existent projector journal) tying two or more shard postings/transfers to one cross-shard operation for retry and reconciliation. |
| **Graded close-only** | Failure response that blocks risk-increasing entry for the affected order/user first and escalates to target-wide `SetTargetStatus` close-only only on a systemic invariant breach; operator reopen requires verified `FillCompletion` or an explicit compensating posting (R3). |
| **Barrier** | Source drain point at which no migrated order is live, all terminal events are applied, and per-target cursors/bindings/dedupe are captured for transfer. |

### 2.4 Invariants

| ID | Invariant |
|---|---|
| I1 | At every committed catalog epoch, exactly one active shard owns a user in a family. No two shards accept mutations for the same user/ranges at different epochs. |
| I2 | Every shard is double-entry and locally zero-sum per asset across all its accounts (`User`, `External`, `Fee`, `Clearing`, `Insurance`, `Funding`). The projector additionally checks global sums across shards. |
| I3 | User available/held never go negative; hold remaining never goes negative; an order's remaining hold equals its required open exposure; positions reconcile with accounts and orders. |
| I4 | Every user-scoped idempotency key moves with the user. Retrying the same key/payload returns the original result; a different payload with the same key is rejected (`DuplicateClientKey`, `TransferConflict`, etc.). |
| I5 | Each engine event/posting is applied at most once per shard side and cursor pages are monotonic; gaps park/close-only, never skip. Cross-shard fills produce exactly one posting per owning side. |
| I6 | Same-shard fills are one atomic Raft entry. Cross-shard fills are two idempotent postings against per-shard clearing accounts; an incomplete posting blocks risk-increasing entry for the affected target/order and alerts. |
| I7 | Migration never has two active writers. Source fence is committed before target activation; target activation is committed before the catalog publishes the new owner. Old/read-only shards reject stale writes. |
| I8 | A migration preserves the logical user-scoped state digest (independent of shard-local sequence numbers) and all per-product invariants; it never silently drops quarantined/unknown orders or pending work. |
| I9 | Read-your-writes is defined inside one `{shard, generation, range_epoch}` using `min_seq`. A `seq` value is never compared across shards; clients include the shard reference in their barrier. |
| I10 | Reference state has one deterministic, monotonic epoch visible to all shards of a family. A shard never accepts a risk decision against a stale/missing risk/mark checkpoint. |
| I11 | Shared mutable balances are not independently replicated: each shard owns its pool sub-ledger/clearing posting, and a coordinator moves value with idempotent paired postings plus a completion record. |
| I12 | Reserved system user IDs (spot bridge escrow, perp `BACKSTOP_USER = u64::MAX - 1`, any operator-configured IDs) are pinned to a designated shard, excluded from normal ranges, never migrated and cannot be used by authenticated retail clients. |
| I13 | Migration admin/import commands are idempotent by `(migration_id, epoch, chunk_index)` and survive controller/client retries. |
| I14 | A source range/state is deleted only after cutover, catalog publication, verification and the retention window; deletion never breaks cross-shard completion records still needed for reconciliation. |
| I15 | The order-system BFF holds no durable user, session or pending-order state: pending intents/intents/outbox/leases are ledger-side, and any ready BFF replica can serve any user. Pod loss, HPA scale-down or BFF shard reassignment moves no data and loses no durable intent. |
| I16 | A BFF shard is a routing/deployment/scale scope, not a safety fence. The ledger state machine rejects stale/wrong-shard writes regardless of stale edge/BFF catalogs; inline BFF engine writes are disabled in sharded mode. |
| I17 | Pending intents become durable in the ledger before the `202` response; retrying the same user/client key on any BFF replica or after a route refresh is idempotent and returns the original intent, never a second one. |
| I18 | Private streams and listen keys have no ownership lease. In multi-replica/sharded mode listen keys/revocations use the shared NATS JetStream KV store; reconnect to any replica is safe (cursor backfill or `RESYNC`+`SNAPSHOT`, with event-id/seq dedupe). |
| I19 | Cross-shard history/wallet merges carry per-section route stamps and per-shard barriers; `seq` is never compared across shards, and a cursor from a superseded route fails explicitly rather than mixing epochs. |
| I20 | Reference state is epoch-and-digest fenced: a shard never accepts a lower `reference_epoch` or a conflicting payload for the current epoch; all shards of a family converge to one digest per epoch or fail closed. |
| I21 | A family backup records a journal barrier: every shard's `(seq, journal_cursor)` and the journal segment covering the barrier are captured together, and restore replays or refuses to serve an inconsistent family. |
| I22 | A shard is retired only when it owns no ranges and its internal balances (clearing, insurance, fee, external, bad-debt/claims) are zero or explicitly transferred/assigned; no value is deleted with a retired shard. |
| I23 | Public JSON never encodes a u64 as a JavaScript number: user IDs, seqs, epochs, cursors and fixed amounts are decimal strings with schema tests. |

### 2.5 Assumptions

- The `user_id` is an authenticated `u64` supplied by the BFF/gateway (`#40a` service auth is still
  a production prerequisite); the ledger does not authenticate users.
- `Fixed` 18-scale arithmetic, deterministic apply (no clock/random/network/DB in apply), OpenRaft
  `0.10.2`, the existing `LogStore`, per-product snapshot formats and the `#43` backing bounds
  remain in force.
- The projector (`#38`) is asynchronous and may lag. It is required for global zero-sum
  reconciliation and cross-shard completion observability but is not on the hot path.
- The live mark/IV/risk checkpoints stay off-ledger observations; only decisions/checkpoints reach
  the ledger (perp D20, options pricer).
- Each family has a control-plane `LedgerFamily` catalog record and per-shard cell CRs
  (`LedgerService` / `PerpLedgerService` / `OptionLedgerService`) managed by the operator.
- A single-shard deployment remains valid: `shard_id = 0`, one range `[0, 2^64)`, all new
  behavior is a no-op fast path.

### 2.6 Relationship to `LEDGER_SCALE_DESIGN.md` (#43) and the current implementation

| Topic | Already in `#43` / current code | What this document adds/changes |
|---|---|---|
| Partition key | Contiguous product + user-range cells; stored map, no pure hash | Explicit **range entries** and per-shard range **sets** (for carving one user/sub-range; default remains one contiguous range; coalesce adjacent entries); `family_id` separates multiple options/perp deployments. |
| Storage | `LedgerStore` + RocksDB/LSM under OpenRaft; in-memory reference (`#43c`) | Requires range-filtered export/import and snapshot-at-seq for large moves; small cells may migrate from the in-memory reference. `LedgerStore` is the production scale prerequisite. |
| Cell map | Replicated/versioned `user → cell` with epoch; router cache/refresh; cell rejects wrong range/stale epoch | Adds `LedgerFamily` catalog (`catalog_epoch`, per-range `range_epoch`, shard `generation`), replicated `ShardConfig`/roles and a `RouteStamp` carried on requests/mutations; adds `WrongShard`/`StaleEpoch`/`RangeMigrating` errors. |
| Cross-cell fills | Pre-trade holds; per-cell clearing accounts; idempotent postings; no 2PC; projector zero-sum | Specifies spot and options posting commands (`ApplySpotPostings`/`ApplyOptionPostings`) analogous to perp's implemented `ApplyPerpPostings`, with a shared pre-validation/undo-journal contract and two-single-side-equals-two-sided property test (R4); defines the replicated per-family router control group/journal, per-shard `PostingReceipt`s, per-shard applied watermarks instead of mandatory empty cursor writes (R2/R6/R7), and graded close-only/reopen (R3). |
| Migration | Freeze range, drain in-flight intents, export/filter state, restore shadow, verify digest, advance epoch, unfreeze; no dual writers; source read-only; rollback window | Adds the complete state machine, chunked staging import with idempotent retries, deterministic resequencing, barrier cursor/binding import, per-product drain gates (funding sweeps, expiry settlement, bridge transfers, quarantines, prepared ADL/backstop orders), per-command draining/fenced matrix (R9), activation-before-catalog-publish ordering, crash recovery table, reverse migration and cleanup retention; adds BFF/edge route reload, retryable 503/423 and private-stream resync during cutover. |
| Internal transfers | Deferred to an explicit coordinator/clearing transfer | Defines the reserve→send→receive→complete transfer saga and commands, with verifiable source `Sent` receipt validation against the catalog generation (R1), atomic per-step transitions, payload-equality conflicts, abort-before-Sent, and source/target completion retention (R11). |
| Perp/options shared state | Perp router D21 and bindings implemented; options ledger one per underlying, sharding deferred | Classifies every product's user-scoped vs reference/global vs cross-shard state; defines per-shard insurance pool sub-ledgers plus coordinator rebalancing (with receipt proof for moves); defines broadcast funding sweeps and option expiry; defines perp cross-shard liquidation/ADL coordinator protocol and local fallback. |
| Bridge | Spot escrow user + idempotent transfer table; single ledger address per worker | Routes each leg via the user's spot shard and a **pinned** escrow shard; family bridge coordinator pages risk shards, sums liabilities and broadcasts backing observations via an appended observation command (not a mutation of an existing command); pending transfers block migration. |
| Order BFF tier | `order_system/` is one stateless Actix Deployment/Service/PDB/HPA per `OrderSystem`; `spec.shards` is alias-Ingress metadata only (inclusive `userIdMin`/`userIdMax`); every pod serves every user/target; no catalog/route concept; one `LedgerClient` per target; per-pod state caches/EventHub/AssetHub/OptionsWsHub/PrivateSocketLimiter; listen keys process-local only when no shared backend is configured (fail-closed NATS KV for multi-replica); replay ring process-local; `--order-entry inline` fallback exists. | Adds a BFF shard catalog + authenticated edge routing (`user_id → BFF shard`), one stateless Deployment/Service/PDB/HPA per BFF shard (single-shard default retained), interchangeable replicas and stateless cross-shard fallback, no ownership leases or user-state migration, shared listen-key/revocation (and replay/rate-limit rules) for multi-replica, route-stamped cursor/per-shard barrier history aggregation, BFF migration/rollout/rollback/readiness/SLOs, and disables inline mode in sharded targets (§3.6, §6.11, §6.12). |
| Adversarial review | Not reviewed before 2026-12-17 | Aligns this design with [`LEDGER_USER_SHARDING_DEBATE.md`](./LEDGER_USER_SHARDING_DEBATE.md) (R1–R12 available in tree): P0 fixes before M2, stop-the-family release rules, bounded user-scoped dedupe (R5), planner hysteresis (R8), negative local `Fee` allowed (R12), and code-evidence corrections; see §10. |
| Release trains | Each ledger has independent wire/snapshot versions and no mixed-version Raft | Specifies appended commands/read keys/snapshot fields, per-product version bumps, appended replacement for field-changing commands, feature gates, stop-the-family rollout order (ledger voters, then workers/BFF), stateless BFF rolling upgrades, tests and metrics. |

---

## 3. Shard/cell topology and routing by user ID

### 3.1 Families and co-location

A **family** is the unit that has one solvency equation and one catalog:

| Product | Family definition | Why this boundary |
|---|---|---|
| Spot | One spot ledger family for the asset universe served by a spot deployment; all spot targets share it. | A user's quote balance funds every spot symbol. Splitting assets/symbols across families would reintroduce cross-family solvency. |
| Perp | One `PerpLedgerService` family; all its perp markets/instruments and USDT collateral. | Isolated margin positions share one collateral account and bridge escrow; funding/ADL/insurance pools are family-wide. |
| Options | One `OptionLedgerService` / underlying family; all expiries and strikes of that underlying. | V1 margin account is per user/underlying over all contracts; risk checkpoints and settlement are per underlying. |

A user's **spot** shard, **perp** shard and each **options-underlying** shard are independent; the
BFF resolves each product's family catalog separately. Cross-product value movement uses the
existing collateral bridge (never a cross-product fill or joint transaction). If D19 unified margin
is ever pursued, it requires a new product family/aggregator, not silently merging these catalogs.

### 3.2 Contiguous ranges vs hashing

| Criterion | Contiguous user range (chosen) | Hash(`user_id`) mod N |
|---|---|---|
| Split/merge/move | Split at a user boundary, carve a sub-range, merge adjacent ranges; only moved rows move. | Every shard move rehashes ~1/N of users everywhere; splits require whole-keyspace rebalance. |
| Hot-user/hot-range move | Explicit stored carve-out of one user/range; audit includes old/new owner and epoch. | Not possible without a separate hot-key map or changing hash salt and mass-migrating. |
| Range scans (funding sweep, expiry paging, console pages) | Ordered user scans map naturally to shard ranges; each shard pages local users by ID. | Scanning all users requires fan-out to every shard; cursor order is global only via coordinator. |
| Locality with BFF shards | Optionally align a stateless BFF shard's user range with a ledger range for locality/capacity; correctness never depends on it. | `OrderSystem.spec.shards` can carry arbitrary ranges, but a BFF shard is a routing/deployment scope, not a state-owning cell; any ready replica can serve any user whose product route resolves to the owning ledger shard. |
| Audit/pinned system users | Reserved IDs sit in an explicit pinned slot. | Harder to pin `BACKSTOP_USER`/escrow without special cases. |
| Load balance | Ranges can become skewed (hot market maker range); mitigated by carve-out/rebalance plan. | Naturally uniform but ignores load skew (hot user still hot). |
| Lookup cost | Binary search over sorted intervals in cached catalog (or a small in-memory index). | One modulo/hash; cheaper but cache already makes lookup ns-scale. |

**Decision:** stored contiguous ranges. `user_id` can be any `u64` (not assumed dense). An entry
is `[from_user, to_user)`; entries are sorted, disjoint and cover all non-pinned IDs. A shard may
own multiple entries after a carve-out; the catalog/planner coalesces adjacent entries assigned to
the same shard. A random/non-contiguous per-user move is represented as up to three entries
(`[from,u)`, `[u,u+1)`, `[u+1,to)`), with the side entries optionally coalesced when on the same
shard. Reserved/pinned users are listed separately and always win over range lookup.

### 3.3 Shard identity, generation, epochs and catalog format

- `family_id: u64` is a stable numeric id interned from `(product, control-plane family name)`;
  external APIs/CRDs use the human name; wire/snapshot use the numeric id.
- `shard_id: u32` is unique within a family (`0` is the legacy single-cell shard; new shards
  allocate 1..N). `generation: u64` increments when a data directory/group is initialized as a
  distinct incarnation; a retired shard id is not reused with retained data.
- `catalog_epoch: u64` is family-wide and increments on every catalog mutation (range change,
  shard add/retire, migration phase change). `range_epoch: u64` is the epoch of an ownership entry
  for that range lineage and is what ordinary requests stamp. A shard stores both the latest
  `catalog_epoch` it has synchronized and the fence/activation epoch of each range it touches.
- **Shard roles:** `active` (serves its ranges), `draining`/`frozen` (serves reads, rejects
  ordinary writes for fenced ranges, allows explicit migration/admin commands), `shadow` (imports
  staged rows and holds a pending range; rejects ordinary user writes), `read_only`/`retired`
  (no writes; retained for audit/backups until deletion). `shard_id = 0` single-cell deployments
  remain `active` with range `[0, 2^64)` and epoch 0.

```json
{
  "family": "perp:default",
  "familyId": 7,
  "product": "perp",
  "catalogEpoch": 42,
  "shards": [
    {
      "shardId": 0,
      "generation": 1,
      "apiAddr": "perp-ledger-0.perp-ledger.default.svc:7000",
      "members": ["10.0.0.11:7001", "10.0.0.12:7001", "10.0.0.13:7001"],
      "role": "active",
      "release": {"wire": 9, "snapshot": 10}
    },
    {
      "shardId": 1,
      "generation": 1,
      "apiAddr": "perp-ledger-1.perp-ledger.default.svc:7000",
      "members": ["10.0.0.21:7001", "10.0.0.22:7001", "10.0.0.23:7001"],
      "role": "active",
      "release": {"wire": 9, "snapshot": 10}
    }
  ],
  "ranges": [
    {"fromUser": 0, "toUser": 500000, "shardId": 0, "generation": 1, "rangeEpoch": 17, "state": "active"},
    {"fromUser": 500000, "toUser": "18446744073709551616", "shardId": 1, "generation": 1, "rangeEpoch": 18, "state": "active"}
  ],
  "pinnedUsers": [
    {"user": 18446744073709551614, "purpose": "perp_backstop", "shardId": 1, "generation": 1}
  ],
  "migrations": [
    {
      "migrationId": "mig-2026-12-17-0001",
      "kind": "split",
      "fromShard": 0,
      "toShard": 1,
      "range": {"fromUser": 250000, "toUser": 500000},
      "phase": "active",
      "sourceBarrierSeq": 918233,
      "targetImportSeq": 41002,
      "catalogEpoch": 42
    }
  ]
}
```

The catalog is served by the control plane. The authoritative transport is a watchable
`LedgerFamily` CRD/manager API (resourceVersion/monotonic `catalogRevision`, atomic replace,
reverted revisions rejected); a ConfigMap/JSON file is a small/degraded mirror for demos and
workers, not the only transport, because Kubernetes ConfigMaps are capped at ~1 MiB and a family
with many ranges/migrations can exceed that. A **single writer** (the control-plane migration
controller using the API server's resourceVersion/CRD status or the manager's own
consensus-backed store) updates it; components never compute ownership independently. Bounds are
half-open `[fromUser, toUser)`. **All u64 values in catalog/API/WS JSON are decimal strings**
(user IDs, seqs, epochs, cursors and 18-scale amounts), not only `toUser = 2^64`; the sketch below
is illustrative and a schema test enforces the string form. A range lookup treats a pinned user as
owned by its pinned shard regardless of range coverage, and range entries must not conflict with
the reserved block.

**Catalog availability and fail-closed semantics (E2):** in sharded mode, every consumer (shard,
worker, router, BFF, edge) persists its last accepted `(catalogRevision, catalog_epoch, digest)`
and accepts a catalog only if the revision is monotonic, the range partition is complete/disjoint,
no range overlaps the pinned block, and the digest matches. A lower/reverted revision, malformed
partition, or digest mismatch is rejected without replacing the last good catalog. A consumer
starting without a valid catalog within a bounded bootstrap timeout is not-ready and rejects
user writes; a running consumer whose watch is unavailable keeps serving from its last good
catalog only while within a bounded staleness lease (marking catalog-stale metrics/alerts) and
fails closed for writes that cannot be route-validated. The single writer commits catalog
mutations with `expectedRevision`/CAS and only after the shard acknowledgement; if its catalog
status write fails after target activation it leaves `CutoverPending` and retries the same
mutation, never rolls the catalog back. A ConfigMap/JSON mirror is non-authoritative: it is
accepted only when its revision/digest matches the authority observation, or in documented
single-replica/dev mode; it is never the sole transport for a production family because the
~1 MiB ConfigMap cap can truncate many ranges/migrations. A sharding-disabled single-shard
deployment keeps its built-in `shard_id=0`/`[0,2^64)` configuration and needs no external
catalog.

A **BFF catalog** (proposed; separate from the family ledger catalogs and owned by the same
single-writer control plane) maps users to stateless order-system BFF shards (§3.6). It carries
`{bffCatalogRevision, shards[{name, generation, ranges[], service, ingressHost, autoscaling,
release}], defaultShard}` and is watched by the edge/gateway and BFF pods. It is a routing and
deployment directory only: the family ledger catalogs remain the ledger `RouteStamp` source, and a
stale BFF catalog can never authorize a ledger write. Current `OrderSystem.spec.shards` ranges are
inclusive `userIdMin`/`userIdMax` alias-Ingress metadata; the proposed BFF catalog uses half-open
`[fromUser, toUser)` ranges consistent with the ledger catalog (CRD compatibility/rename is O17).

### 3.4 Routing components

| Component | Route key | Behavior |
|---|---|---|
| Edge / auth gateway (proposed) | authenticated `user_id`, path/WebSocket, BFF catalog revision | Resolves `user_id → BFF shard` service from the BFF catalog (no client-selected shard URL, no `409 user_shard`); forwards REST and private WebSocket upgrades to any ready replica of the home BFF shard (no sticky session). If the home BFF shard has no ready replica, edge may fall back to any other ready BFF shard because the BFF is stateless; it still resolves product routes in the BFF/ledger. On stale BFF catalog it refreshes once; affected sockets can be drained/reconnected after a catalog revision change. |
| Order BFF shard (proposed; current single Deployment) | authenticated `user_id`, product, family, BFF route stamp | Each shard is a stateless Actix Deployment/Service/PDB/HPA with interchangeable replicas serving its user range (and, as stateless fallback, any user); pods cache family catalogs. Resolves the owning ledger shard per product family; sends user-scoped writes/reads to that shard leader (or follower for reads with `min_seq`); includes ledger `RouteStamp`. On `WrongShard`/`StaleEpoch`/`StaleGeneration` refresh the family catalog once and retry with the same client idempotency key; `RangeMigrating` → retryable 503/423 `Retry-After`. No durable user/session state; pending intents stay in the ledger. Multi-user batch groups items by destination route; results are per-item, no cross-shard atomicity. |
| Product CLI/admin | `--family` + `--user` or explicit `--shard`; catalog API for resolution | Read-only console/status can query all shards; mutating admin/migration commands go to the target shard through the catalog/controller. Order lookup by `order_id`/intent id requires owner resolution via a user/route key, directory or projection. |
| Dispatcher | per shard (or family worker with per-shard clients) | Ledger-side only; independent of BFF pods. Claims local outbox via replicated `ClaimOutbox`; writes only engine orders for local users; records binding with local shard id/generation. Stops claiming during `frozen`/`shadow` for fenced ranges; target shadow never dispatches before activation; BFF pod scale-down/loss never affects dispatch or leases. |
| Router/ingestor | one per engine target, per family | Consumes the target stream once via a lease-elected router backed by a small replicated **per-family router control group** (per-target cursors + durable `FillCompletion` journal; §6.4). Reads binding logs from all shards (`bindings_page` perp; new spot/options equivalents); same-shard fills → `ApplyEngineEvents` (spot/perp/options); cross-shard fills → one posting per side (`ApplyPerpPostings`, new spot/options postings). Shards apply journaled pages forward from per-shard watermarks and keep readable `PostingReceipt`s; no mandatory empty cursor write to every shard. |
| Risk/funding/expiry/bridge workers | family coordinator + per-shard readers | Reference epochs broadcast to all shards; risk scans page each shard and submit decisions to the owning shard; bridge pages each risk shard and routes spot legs via user's spot shard + pinned escrow shard; expiry broadcasts status/price and pages settlement across shards. |
| Operator/migration controller | catalog family, shard id, migration id | Creates shadow cells, sends replicated `SetShardConfig`/`BeginMigration`/`ActivateRange`/`ReleaseRange`, serializes conflicting migrations, advances family and BFF catalogs only after shard acknowledgements/route readiness. Renders one stateless Deployment/Service/PDB/HPA per BFF shard in sharded mode and the edge route/BFF catalog. |
| Projector/observability | all shards + catalog + BFF/edge metrics | Asynchronous read model only: tails each shard's committed log; aggregates family views, readable posting receipts/completion records, clearing/insurance zero-sum; emits per-shard, family and BFF-shard metrics; never writes ledger state and is not the completion journal. |

#### 3.4.1 Route resolution and route stamp

```text
resolve(family, user):
    catalog = cache.get(family)                     # epoch E
    if user in catalog.pinnedUsers: return pinned entry
    entry = binary_search(catalog.ranges, user)     # [from, to) contains user
    return RouteStamp {
        family_id: family.id,
        shard_id: entry.shardId,
        generation: entry.generation,
        range_epoch: entry.rangeEpoch,
        catalog_epoch: catalog.epoch,
    }

submit(user_scoped_command):
    stamp = resolve(family, command.user)
    for attempt in 1..=2:
        response = shard_client(stamp).submit(Routed { stamp, command })
        if response is WrongShard | StaleEpoch | StaleGeneration:
            catalog = refresh(catalog)              # never retry on a different shard
            stamp = resolve(family, command.user)   # with a new idempotency key only if none
            continue
        if response is RangeMigrating:
            wait_until_activated_or_backoff(stamp)  # source rejects; target may not be active yet
            continue
        return response
    fail(SERVICE_UNAVAILABLE, last_error)
```

Rules:

- **User-scoped commands** are resolved by `user` (or by the owning order/position derived from a
  user-scoped request). `Cancel*`/`Amend*` requests from the BFF carry the authenticated `user_id`
  for routing; the ledger itself still looks up `order_id` locally (order IDs are only unique
  within a shard unless the caller supplies the owner; the projection/console resolves owner
  before admin lookup). New/updated APIs must reject a cancel/amend without a route key.
- **Worker/system commands** are classified explicitly: a same-shard posting/ingest/claim goes to
  one shard; a global gate/reference update is broadcast by the coordinator with a stable
  idempotency/epoch to every active shard; cross-shard operations use the coordinator/saga
  commands in §6.
- **Forwarding:** a follower returns `ForwardToLeader` as today; a shard never silently forwards a
  user write to another shard. The BFF/router may perform the one refresh-and-retry above with the
  same client idempotency key. A request already committed before a fence is returned normally; a
  request rejected by the fence is safe to retry on the target because its client key moved with
  the user state and is either absent (not applied) or returns the original result (already
  applied).
- **Read-your-writes:** every write/read response carries
  `{family_id, shard_id, generation, range_epoch, seq}` (the existing `seq` plus route metadata).
  A client's barrier is that tuple. A follower read passes `min_seq` and the same route tuple; if
  the tuple is stale it refreshes the catalog. After migration, the first response/target read
  establishes a new barrier; clients must not pass a source `seq` to the target.
- **New error codes** (appended per product): `WrongShard`, `StaleEpoch` (range/catalog epoch or
  generation mismatch), `RangeMigrating` (source/range frozen or target not yet active),
  `ShardFrozen` (shard role rejects all ordinary writes), `MigrationConflict`,
  `UnknownMigration`, `ImportPending` (target not ready), `TransferConflict` (reused where
  existing). BFF maps `RangeMigrating` to a retryable `503`/`423` with `Retry-After` and
  `WrongShard`/`StaleEpoch` to an internal refresh/retry (never a user-visible idempotency-consuming
  failure). For user-facing history cursors, a cursor from a superseded route returns a typed
  `stale_cursor`/`resync_required` response carrying the current route stamp (§6.12). Reference
  and journal supervision errors (`StaleReference`, `ReferenceConflict`, `FencedRangePosting`)
  are distinct from these user-route errors and are handled by the coordinator/operator paths
  in §6.4 and §8.4.
- **BFF route resolution:** the edge resolves `user_id → BFF shard` from the BFF catalog and
  forwards to any ready replica of that shard; the BFF pod then resolves each requested product's
  ledger `RouteStamp` from its cached family catalog. The two resolutions are independent: a user's
  spot ledger shard, perp ledger shard and each options-underlying ledger shard may differ, and a
  BFF shard's user range is a scalability/locality choice, not a ledger ownership claim. The BFF
  never trusts its cached catalog as a fence; the ledger validates the stamp.
- **BFF failover/retry:** a request or reconnect may land on another ready BFF replica (same shard
  or stateless fallback shard) at any time. It re-resolves the catalog, forwards the client's
  route-scoped barrier `min_seq` when present (or drops it if the route changed) and retries only
  idempotent writes with the same client key. In-flight writes rejected by a fence are safe to
  retry on the target; an already-committed write returns its original result or is observable via
  the durable intent/status endpoint.
- **Catalog staleness fails closed (E2):** a shard, worker, router, BFF or edge that has not
  validated a fresh catalog within its staleness lease stops accepting new user writes for
  affected routes (`503`/typed stale-catalog error; reads may continue from last known state) and
  reports not-ready where the dependency is required. Retries after a catalog reload reuse the
  same client key; the ledger fence still rejects any stale route stamp.

### 3.5 Rebalancing, split, merge and planner

- **Trigger:** shard reaches 80% of any product envelope dimension (spot account rows/holds,
  perp positions/risk state, options positions/contracts, snapshot size, live heap, apply rate or
  read budget), or a hot user/range is identified; `#43` deferral triggers remain.
- **Plan output (read-only):** `kind: split | merge | carve`, `fromShard`, `toShard` (existing or
  newly created), `range(s)`, expected rows/bytes, drain impact (open orders/positions/conditionals/
  bridge transfers/quarantines), target capacity headroom, epoch transition, estimated freeze
  window. The planner is deterministic from catalog + per-shard stats; operator/controller applies.
- **Split:** divide `[a,b)` into `[a,c)` and `[c,b)` (or a carve `[c,d)`). One side remains on the
  source shard (same Raft group/generation); the moved side goes to a new shard (generation 1) or,
  for a merge, to an existing shard. If a carve leaves two entries on the source, the catalog
  stores both; adjacent entries on one shard are coalesced.
- **Merge:** move `[a,b)` from source into an existing target whose range is adjacent (or insert
  as a range entry on target), verify target capacity, then retire source when it has no ranges.
- **Serialization:** at most one migration may own a range; at most one migration may target a
  given shard at a time (configurable target migration concurrency, default 1) and one per source
  range; the catalog records a migration lock. Migrations across unrelated shards can run
  concurrently.
- **Hot-user moves** are carve-outs with a short freeze and no global shard stop; they still use
  the same drain/import/cutover protocol and are subject to scheduler fairness/rate limits.
- **Hysteresis, cooldown and user notice (R8):** the planner must not oscillate on an 80% boundary:
  require a sustained trigger window, a per-shard/per-range cooldown after any migration (including
  aborted drains), a minimum freeze budget and a carve-out cost model (expected cancelled orders,
  drain duration, repeat-move risk). Automated moves are gated behind O16; v1 is operator-approved.
  A migration notice/status is exposed through the BFF/console to affected users (migration phase,
  retryable `RangeMigrating`, expected resume) and operators can abort before activation.
- **BFF shard planning is independent and stateless:** BFF shard range splits/carves/rebalances are
  deployment/edge-route changes over the same stateless pods (add/scale a BFF Deployment, shift the
  BFF catalog/edge route, drain the old shard's sockets); no user-state export/import, fencing epoch
  or drain blocker applies to the BFF tier itself (§3.6, §6.11).

---

### 3.6 Order-system BFF shards: stateless, HPA-scalable routing scopes

**Current/landed (verified in tree, 2026-12-18):** `order_system/` is a stateless Actix BFF. The
control plane renders **one** Deployment/Service/PDB/HPA per `OrderSystem`
(`k8s_control_plane/src/render.rs`), with rolling `maxUnavailable: 0`/`maxSurge: 1`, HPA CPU target
70% (scale-up 30 s window/100% policy; scale-down 300 s window/50% policy), PDB
`maxUnavailable: 1` + `unhealthyPodEvictionPolicy: AlwaysAllow` (one healthy disruption at a time;
an unhealthy/terminating pod never blocks a drain; a single-replica deployment can still be
drained),
`terminationGracePeriodSeconds: 30`, a `preStop` `sleep 5`, a dedicated health port and
startup/readiness/liveness probes. On SIGTERM the BFF marks itself draining: `/ready` returns `503`
`{"ready":false,"draining":true}` (liveness `/health` stays `200`), new non-probe requests get a
retryable `503` envelope (`code: -1001, kind: "draining"`, `Retry-After: 1`), private WebSockets
close with `1012`/`"server draining; reconnect"` (no `listenKeyExpired`), and Actix drains within
`--shutdown-timeout-ms` (default 15 s). Multi-replica systems require a non-empty `natsUrl` and
`optionsListenKeyBucket` (`validate_order_systems` rejects otherwise), render
`--require-shared-listen-keys` (startup fails if the NATS KV bucket cannot be opened), and a
configured NATS store never falls back to process-local keys (typed `503
listen_key_store_unavailable`). With `--nats-url` the same shared facade backs the per-identity
rate-limit counters (`<bucket>-ratelimit`) and the aggregate per-user private-socket cap
(`<bucket>-sockets`, per-pod leases renewed every 10 s and released on disconnect, stale after
30 s), while the global 8,192 socket ceiling stays per replica; degraded shared operations fall back
to the per-replica safety cap and increment `order_rate_limit_degraded_total` /
`order_private_socket_shared_cap_degraded_total`. The options ledger feed starts lazily on the
first admitted options private socket, so an idle replica holds no feed task. The operator records
the observed HPA/PDB in additive `OrderSystem.status.hpa`/`status.pdb` blocks and the Prometheus
`match-order-system` job scrapes each BFF pod's `/metrics`.
Every pod receives the same target list (static `--targets` plus optional reloadable
`--options-targets`) and every pod serves every user and every target. `OrderSystem.spec.shards`
currently holds inclusive `userIdMin`/`userIdMax` entries and produces alias Ingress hosts, but all
hosts target the same single Service; it is capacity metadata, not per-shard enforcement
([`GATEWAY_ROUTING.md`](./GATEWAY_ROUTING.md) §G; historical `409 user_shard` was removed).
In the process:

- `LedgerEnforcement` wraps **one** `LedgerClient` per target with
  `LedgerReadMode::PreferFollower`; there is no catalog/router/route-stamp concept yet.
- User state lives in the ledger; the BFF holds only ephemeral per-pod data: a 1 s
  `(depth, user_id)` state cache (bounded 256 views), a 1 s full-book cache, perp user-state cache,
  target-phase cache (500 ms TTL/750 ms probe), incremental `trade_fills` cache, a demo-only
  per-sequence `leverages` map, and a per-pod `min_applied` engine barrier. Writes/events clear
  local caches.
- Private sockets use per-pod `EventHub` (one engine event watcher per target, 4,096-event local
  ring), `AssetHub` (one shared poll per `(target,user)` per pod, 1 s→5 s backoff),
  `OptionsPrivateState` (`OptionsWsHub`, local `last_overview`, local per-user replay ring of 512
  frames/1,024 users), and a per-replica `PrivateSocketLimiter` (8,192 total, 16/user).
  `ListenKeyStore` uses process-local storage only for single-replica/dev; a configured NATS
  JetStream KV bucket (`--nats-url` + `--options-listen-key-bucket`) is required for multi-replica
  and never falls back locally on a failed operation (typed `503`). One `<bucket>.revoked`
  subscription per process fans revocation out to both desk and options sockets. Desk reconnect
  backfill reads the
  engine retained event window when the cursor is in range; options reconnect replays the local
  ring and falls back to `RESYNC`+`SNAPSHOT` when out of range. `POST /api/v1/orders` and
  perp/options placement return a durable `202` with a status URL; pending intents/outbox and
  `ClaimOutbox` leases are entirely ledger-side.

**Proposed sharded mode:** keep the BFF stateless while making it **sharded along the same
user-range key space**:

1. **BFF shard = routing/deployment/scale scope, not a state owner.** A BFF shard `B_i` owns a
   sorted set of `[fromUser, toUser)` ranges for routing/locality and renders its own
   Deployment/Service/PDB/HPA (and optional per-shard Ingress host/service). It has interchangeable
   Actix replicas that all share the same target list and read the same watchable catalogs. There is
   no per-user pod ownership, no sticky session requirement and no BFF snapshot/snapshot-restore.
   Align BFF ranges with a chosen ledger family's ranges when convenient for locality, but the BFF
   remains free to front a user's different ledger shards per product family because it resolves
   each family's `RouteStamp` at request time.
2. **Routing is in the BFF catalog + authenticated edge.** A versioned BFF catalog
   `{bffCatalogRevision, shards[{name, generation, ranges[], service, ingressHost, autoscaling,
   release}]}` is written by the control plane (watchable ConfigMap/JSON with monotonic revision;
   reverted revisions rejected) and consumed by the edge/gateway and BFF pods. The edge resolves
   authenticated `user_id → BFF shard` and forwards to any ready pod of that shard's Service. The
   base public host is preserved; clients do not pick a BFF shard URL. If the home shard has zero
   ready pods, the edge may route to any other ready BFF shard as a stateless fallback (the BFF
   re-resolves ledger routes and carries no user state), subject to capacity/rate limits.
3. **Any replica serves any user in its shard; pod identity is irrelevant.** A request or private
   socket can land on any ready replica of the shard (or a fallback shard), and a reconnect after
   scale-down/pod loss/route change is just a fresh catalog resolution. The edge/Service may use
   ordinary load balancing; no consistent hashing, session affinity, ownership lease or handoff
   protocol is required for correctness.
4. **HPA scales each shard independently while staying compatible with stateless execution.** Each
   BFF shard keeps its own HPA (min/max/CPU; optionally RPS/active-socket metrics later, O22) and
   PDB. Scale-up adds ready replicas behind the same Service, immediately serving traffic; scale-down
   or rollout sets readiness `draining`, stops accepting new requests/upgrades, finishes in-flight
   REST calls, sends a reconnectable close (1012/going away) to private sockets and exits within
   `terminationGracePeriodSeconds`. Clients reconnect to the edge and land on any remaining ready
   pod; they fetch a fresh `SNAPSHOT`/cursor backfill from the ledger/engine/shared store. Pending
   intents are untouched because they live in the ledger; `dispatcher`/router/ingestor leases are
   ledger-side workers, never BFF pods.
5. **Per-pod ephemeral data is explicitly not ownership.** Caches, `EventHub` watchers/rings,
   `AssetHub` pollers, `OptionsWsHub` sockets, `last_overview`, local replay rings and
   `PrivateSocketLimiter` slots are per-pod and disappear on scale-in. Shared state that must
   survive pod loss moves to an existing/shared store: listen keys/revocations in NATS JetStream KV
   (mandatory for multi-replica/sharded mode; process-local fallback is single-replica/dev only),
   optional shared replay ring/target-event fan-out over NATS (O19), and shared rate-limit/private
   cap accounting or edge enforcement (O20). Exact cache/listener/replay rules are in §6.11.3.
6. **BFF shard route stamp is for routing/observability, not fencing.** Responses/logs carry
   `BffRouteStamp { bff_shard, bff_generation, bff_catalog_epoch }` plus the ledger
   `RouteStamp { family_id, shard_id, generation, range_epoch }` for the actual ledger call. On a
   BFF catalog change the edge maps new requests to the new shard; old pods drain sockets and can
   still finish in-flight work. Because no state moved, rolling back the edge route or scaling the
   old shard back up is safe.
7. **Sharded mode requires ledger-only entry.** `--order-entry inline` writes the engine from the
   BFF and bypasses the durable ledger intent/fence contract; it is rejected in sharded mode. All
   order/cancel/amend requests use the ledger `PlaceIntent`/`CancelIntent`/`AmendIntent` (or perp/
   options equivalents) with the authenticated user's route, and `202` status polling resolves the
   route on any replica. Cancel/amend/status APIs must carry or derive the authenticated `user_id`;
   an intent/order id alone is not a cross-shard key (order ids are shard-local unless a directory/
   global id scheme is added, O23). Multi-user batches group items by owning route and return
   per-item results with no cross-shard atomicity, respecting the shared submit limits (128
   commands / 256 weight; `DEFAULT_ENTRIES_PER_WRITE = 8`).
8. **BFF-shard affinity is an optimization, not a correctness requirement.** The edge resolves
   `user_id → BFF shard` to improve locality/capacity isolation, but every BFF replica can serve
   every user (the ledger route is resolved inside the pod). A deployment without an authenticated
   edge (#40a) may run BFF shards in **spread mode**: the Service/Ingress load-balances across all
   BFF shards, each pod serves any user, and per-shard HPA still isolates capacity. Spread mode
   changes no ledger fence and no BFF state; it only gives up the locality/affinity optimization.
   The BFF catalog/edge route can be enabled later without a data migration.

```json
{
  "bffCatalogRevision": 7,
  "shards": [
    {
      "name": "users-0",
      "generation": 1,
      "ranges": [{"fromUser": 0, "toUser": 1000000}],
      "service": "orders-users-0.default.svc:24300",
      "ingressHost": "users-0.orders.match-eu-1.example",
      "autoscaling": {"minReplicas": 2, "maxReplicas": 8, "targetCpuUtilization": 70},
      "release": {"image": "matchengine-order-system:sharded-v1"}
    },
    {
      "name": "users-1",
      "generation": 1,
      "ranges": [{"fromUser": 1000000, "toUser": 2000000}],
      "service": "orders-users-1.default.svc:24300",
      "ingressHost": "users-1.orders.match-eu-1.example",
      "autoscaling": {"minReplicas": 2, "maxReplicas": 8, "targetCpuUtilization": 70},
      "release": {"image": "matchengine-order-system:sharded-v1"}
    }
  ],
  "defaultShard": "users-0"
}
```

The sketch is illustrative: the current single-shard mode is one shard covering `[0, 2^64)` with
no edge split; the proposed mode reuses the existing `OrderSystem` Deployment/Service/PDB/HPA
rendering per shard and adds the edge route + BFF catalog. Exact CRD field names/shape are O17.

---

## 4. Data ownership and state model per product

### 4.1 Classification rules

1. **User-scoped (moves with the user):** any row keyed by `User(user)` or by an order/position/
   decision belonging to that user, including idempotency keys and user history retained for
   replay. It is exported from the source, staged/imported on the target, and removed from the
   source at release.
2. **Family reference/global (replicated on every shard, not moved):** configuration and
   deterministic observations needed to validate any user locally: symbol/asset registry (spot),
   instruments (perp), contracts/policies/checkpoints (options), mark/funding state, contract
   statuses, target close-only gates, reference schemas/asset ids and risk parameters. These are
   bootstrapped on a new target from control plane/current source snapshot and kept in sync by
   broadcast commands with monotonic epochs. Each broadcast carries `(reference_epoch, digest)`; a
   shard accepts only the next epoch or an identical retry, rejects a lower epoch
   (`StaleReference`) and same-epoch/different-digest (`ReferenceConflict`), and alerts. The
   coordinator is lease-fenced; bootstrap validates the same digest. They are **read-only for user
   commands**.
3. **Family mutable shared (not replicated as a live balance):** insurance pools and any
   family-wide risk/clearing exposure. Each shard keeps its own balanced sub-ledger; a stateless
   coordinator/rebalancer moves value with idempotent paired postings and completion records.
   Global totals are projections/sums; never two independent editable copies of the same balance.
4. **Cross-shard/cross-product references:** engine sequences/bindings, per-shard clearing
   accounts, cross-shard transfer records, completion records, bridge transfer references,
   external refs and router cursors. These are explicitly keyed by shard/generation/event id and
   reconciled by the router/projector/coordinator. `PostingReceipt`s are retained on the shard that
   applied the side (not moved with a user) through the completion/audit retention window; they are
   read by fill key, not user range.

The current in-memory structures are small enough to inspect; the tables below name the exact
state fields to classify. New per-user dedupe indexes/keys are a required snapshot change (§7).

### 4.2 Spot ledger (`LedgerState`)

| State field | Class | Treatment on migration / sharding |
|---|---|---|
| `accounts` (`AccountOwner::User(u)`) | User-scoped | Move rows for users in range with holds. `External`/`Fee`/`Suspense`/`BadDebt(family)` and new per-shard clearing rows stay local shard accounts (not moved; each shard balanced; `BadDebt` may be negative internal). |
| `holds` (`hold.user`) | User-scoped | Must have no open-order holds after drain; a non-order hold (withdrawal in progress, manual/suspense reservation) **blocks** the migration until it is completed or released — never move a hold tied to an in-flight external operation. |
| `orders` (`OrderIntent.user`, incl. `pending_amend`, `engine_order`) | User-scoped | All working orders must be terminal after drain; move retained terminal order rows and their `client_order_ids`; remap sequence numbers on import. |
| `client_orders` `(user,target,client_key)`; `client_order_ids` (`OrderId→String`) | User-scoped | Move; retry after cutover returns original result or conflicts identically. |
| `outbox`, `outbox_leases` per order | User-scoped (must be drained) | No Pending/Quarantined/active-lease records for migrated orders at cutover; Done/Dead records move with order history. Target shadow never claims. |
| `seen_external` `(kind, external_ref)` | Needs user-scoped key | Current key is global. New sharded state keys by `(user, kind, external_ref)` (or adds an owner index) so the user's idempotency moves; escrow/pinned users stay pinned. Export/import and digest include only the user's entries. |
| `seen_fills` `(engine_id,log_index,ordinal)`, `seen_settlements` | User-scoped via role/order key + bounded retention | Current `seen_fills` is a global **unbounded** map (`FxHashMap<FillKey,u64>`), which cannot be carved out as written (R5). Sharded schema keys fill dedupe by `(user, role/order_id, (engine_id, log_index, ordinal))` with bounded retention (ring/watermark anchored to the per-target engine cursor, large enough that a migrated user's terminal events cannot replay), retained `PostingReceipt`s for audit, and export/import/digest filtering for the user's rows. Settlement batch ids are cell-scoped/idempotent per posting. Barrier cursors prevent replaying pre-cutover events. |
| `sequence_orders` `(target,seq)→order_id` | User-scoped binding | Move terminal entries for migrated orders; new bindings are written only on the owning shard. Router cursor starts at barrier so no pre-cutover replay is relied upon. |
| `engine_cursors` `(target,engine_id)→EventId` | Per-shard progress | Not user data; target imports the barrier cursor for every family target so router page alignment/start logic sees a consistent non-mixed cursor set. |
| `target_status` `TargetId→close_only` | Family reference/gate | Broadcast identical gate to every shard; new target starts with current gate snapshot. Migration does not clear it. |
| `terminal_orders` index, `terminal_watermark`, `seq` | Derived/shard-local | Rebuild index from imported orders; reset target watermark to 0 (safe retention; new cap prunes later); assign target sequence block. |
| `AssetId`/`TargetId` registries and clearing accounts | Family reference/internal | `AssetId` and target ids are family-wide constants; clearing accounts (`AccountOwner::Clearing`) are local per shard and never moved. |

Spot additions required for sharding: a router binding log (`(target, seq)→(order_id,user,shard,
generation)`), `ApplySpotPostings` for cross-shard sides, per-shard `ShardConfig`, `TransferRecord`
for cross-shard user transfers, and per-user dedupe keys noted above. The existing single-cell
`Deposit`/`Withdraw`/`Transfer`/`SettleFill`/`SettleBatch`/`ApplyEngineEvents` semantics remain
unchanged.

### 4.3 Perpetual ledger (`PerpState`)

| State field | Class | Treatment |
|---|---|---|
| `accounts` (`User(u)`), `holds` (`hold.user`) | User-scoped | Move available/held collateral for range; `External`/`Fee`/`Clearing`/`Funding`/`Insurance(pool)`/`BadDebt(family)` are local shard internal accounts. `BadDebt`/claim rows may be negative (internal only) and are never user balances; global claims are summed by the projector. |
| `positions` `(user,instrument)`, derived `user_positions`, `reduce_reserved` | User-scoped | Move open/closed positions and reserved reduce-only volume (drained/no open reduce orders after drain; assert reservations zero or move consistently). `risk_index`/`instrument_positions`/`position_counts`/`open_interest` are local derived indexes rebuilt/summed per shard. |
| `orders`, `client_keys`, `client_order_ids`, `conditionals`, `conditional_client_keys` | User-scoped | Drain working orders/triggered conditionals; cancel pending conditionals and release holds; move terminal/history rows. |
| `decisions`, `decision_queue`, `active_liquidations`, `active_adls` | User-scoped + retention | Block migration while an active liquidation/ADL order/position is `Liquidating`; move retained decision history for the user. `adl_index` is derived local (rebuilt); cross-shard ADL uses a coordinator query, not a moved global index. |
| `outbox`, pending/target indexes, `outbox_leases`, `order_created`, `terminal_orders`, `terminal_conditionals`, `terminal_watermark` | User-scoped/must drain + derived local | Drain pending; target never claims before activation; target watermark reset; indexes rebuilt. |
| `sequence_orders`, `bindings`, `binding_log`, `router_seq` | Binding (user rows) + shard-local log | No live user orders at cutover; move retained terminal sequence mappings for lookup; target initializes router bookkeeping from barrier; source tombstones/retention prevent reuse. New bindings on target carry `cell=target shard_id`, generation/epoch. |
| `seen_fills` ring, `seen_transfers`, `transfers` | User-scoped via owner index | Move fill/transfer dedupe for the user's terminal orders/transfer ids. Current `seen_fills` ring is keyed by `(target, log_index, ordinal)` without a user/role key; sharded schema adds `(user, role/order_id, event_id)` keying with bounded retention/watermark anchored to the target cursor (R5) so two shards can remember different sides of the same fill and carve-outs are exact. `seen_transfers` move for user's bridge/insurance transfer ids. |
| `bridge_transfers`, `user_bridge_transfers`, `bridge_pending/complete/failed`, `bridge_terminal` | User-scoped + family backing | Pending/failed transfers must be resolved (complete/fail) before fence; terminal user history moves with user. `bridge_backing` is family reference observation broadcast by bridge coordinator. |
| `insurance_pools` | Family mutable shared → pool sub-ledger | Each shard holds local `Insurance(pool)` balance as part of its zero-sum books; family balance is the sum; `FundInsurance` is routed/distributed to shards; rebalancing uses paired `DebitInsurance`/`CreditInsurance` postings + completion record (or a pinned vault shard). |
| `instruments` | Family reference | Identical `InstrumentSpec` on every shard via `ConfigureInstrument` broadcast/bootstrap; not moved; validated by digest/epoch on target. |
| `mark_checkpoint`, `mark_epoch`, `funding`, `funding_sweeps` | Family reference/progress | `SetMarkCheckpoint` and `BeginFundingSweep` are broadcast with monotonic epoch/index; every shard has the same mark/funding epoch. Per-shard funding sweeps page local positions; no incomplete sweep is left at migration fence (or the coordinator completes/restarts it). |
| `target_status` | Family gate | Broadcast to all shards; router sets/clears on every shard. |
| `engine_cursors` | Per-shard progress | Barrier import; page-aligned per target. |
| `seq`, `outbox_seq`, `router_seq`, derived counters | Shard-local | Target assigns new seq block; counters/indexes rebuilt from imported rows. |

`BACKSTOP_USER = u64::MAX - 1` is a reserved `UserId` and must be pinned to the family's
system/backstop shard (generation recorded); its positions/orders/insurance-funded margin are
never part of a migratable range. The backstop shard is the natural owner of the insurance-vault
sub-account that funds bankruptcy-price backstop orders.

### 4.4 Options ledger (`OptionState`)

| State field | Class | Treatment |
|---|---|---|
| `accounts` (`AccountKey::User(u,asset)`), `holds` (`hold.user`) | User-scoped | Move user collateral/holds; `External`, `Fee`, `Clearing`, `Insurance(pool,asset)` and `BadDebt(family)` stay local shard sub-ledgers. `BadDebt` may be negative (internal only); user buckets never are. |
| `positions` `(user,contract)`, `user_positions`, `reduce_reserved` | User-scoped | Move positions; derived `contract_positions`, `contract_open` (OI/count) are local and family totals are sums. Block migration while the user's contract is in `Settling`/mid-expiry page. |
| `orders`, `client_keys`, `client_order_ids`, orders indexes (`user_orders`, `user_open_orders`, `contract_*`, `orders_recent`), `outbox`, leases, pending index, `sequence_orders` | User-scoped + local derived | Drain working orders/outbox; move terminal history and user/contract order rows; rebuild indexes; target starts with current `target_status`. |
| `fill_records` `(log_index,ordinal,order_id)` and derived `user_contract_fills` | User-scoped history | Move fill records for the user (and rebuild derived index); archive/retention applies per shard; target keeps user trade history queries. |
| `settlement_records` `(contract,user)`, `settlements_by_user`, `margin_decisions`, `liquidation_decisions`, `liquidation_by_user`, `margin_by_contract`, `liquidation_by_contract` | User-scoped records | Move per-user settlement/liquidation/margin records; contract-level decision indexes are derived local; `ExpirySettlement` is family reference (below). |
| `bridge_transfers`, `bridge_by_user`, `transfers`, `bridge_pending`, `asset_liability`, `bridge_backing` | User-scoped + family | Drain pending transfers; move terminal user history; `asset_liability` recomputed/summed; `bridge_backing` broadcast observation. |
| `contracts`, `risk_policies`, `risk_checkpoints`, `insurance`, `settlements` (`ExpirySettlement`), `settlement_cursor` | Family reference / shared mutable | Contracts, policies, checkpoints and immutable expiry settlement records are replicated reference data with monotonic epochs/status via broadcast; insurance is a pool sub-ledger sum; `settlement_cursor` is per shard over local users, while the expiry coordinator tracks per-shard completion. |
| `target_status`, `engine_cursors`, `seen_fills`, `seen_fill_order` | Family gate / shard progress/dedupe | Broadcast gate; per-shard applied-page watermark from the router control journal (no mandatory empty cursor writes); barrier cursor import; fill dedupe keyed `(user, role/order_id, (target, log_index, ordinal))` with bounded retention/watermark anchored to the engine cursor (R5) so a moved user's dedupe is exact. |
| `user_events` | Ephemeral local | Not replicated/not moved; a BFF private stream reconnects to any ready BFF replica and gets `RESYNC`+fresh `SNAPSHOT` from the owning shard (or cursor replay from a shared replay store, O19) after a catalog switch; no BFF ownership lease. |

Options needs a router binding log and `ApplyOptionPostings` (one side's fill/lifecycle posting)
because `ApplyOptionEvents` currently resolves both sides within one cell. `OptionFillRecord` rows
are naturally user-scoped and should be exported with the user; settlement batches are paged per
shard by the family expiry coordinator (§6.7).

### 4.5 Cross-shard and cross-product references

- **Engine sequence bindings** are written at bind time with `(target, engine_sequence, order_id,
  user, shard_id, generation, binding_seq)`. The router reads all shard binding logs; a binding
  for a live order exists only on the owning shard. Migration drains live orders, moves retained
  terminal mappings, and initializes all-target barrier cursors; new orders after activation bind
  on the target.
- **Clearing accounts** are local to each shard and per asset (`AccountOwner::Clearing` in perp;
  `AccountKey::Clearing(asset)` in options; add the same internal owner/row to spot). A
  cross-shard fill posts the local user's leg against the local clearing account. Global
  reconciliation is `Σ user + Σ clearing + Σ other internal = 0` per asset (the projector sums
  shard canonical states).
- **Cross-shard transfer/completion records** use deterministic ids (`transfer_id`,
  `migration_id`, `decision_id`, `(engine_id, log_index, ordinal)` plus side/role) and are stored
  on both the source and destination shard (or in the replicated router/coordinator record) for
  retry and reconciliation. Receipts are verifiable: transfer `Sent` and insurance moves emit a
  receipt validated by the receiver against the current source shard/generation/seq/fence and the
  catalog generation (R1); fill completion lives in the replicated per-family router control group
  plus readable per-shard `PostingReceipt`s (R2). Per-user dedupe keys/retention are schema-level
  requirements for spot/perp/options (R5).
- **Posting receipts are retained, not moved.** A `PostingReceipt` is owned by the shard that
  applied that side and is keyed by `(fill_key, role)`; it stays on that shard through the
  completion/audit retention window even if the user later migrates, so repair/reopen can still
  prove the side applied. Receipts are read by fill key, not by user range; `ReleaseRange` retains
  receipts referenced by an open `FillCompletion` or audit record (E14).
- **Reference state is digest-fenced.** Every shard stores `ReferenceState { epoch, digest,
  payload }`; a bootstrap/import validates the same digest, and a broadcast accepts only the next
  epoch or an identical retry. Same-epoch/different-digest is `ReferenceConflict` and alerts
  (E1).
- **Bridge references** use namespaced external refs (`BRIDGE_REF_NAMESPACE | transfer_id`) and
  pinned escrow/backstop users; the user-facing leg is routed to the user's spot shard while the
  escrow leg is routed to the pinned escrow shard.
- **Cross-product margin** is deferred (D19); spot/perp/options only reference each other through
  bridge transfers and shared control-plane contract/catalog identity.

---

## 5. User-data migration, split and merge protocol

### 5.1 Choices and safety model

- **No dual writers.** A user range is written by exactly one active shard at a time. Between
  source fence and target activation there is a short write gap (writes receive
  `RangeMigrating`/retry); reads can continue from the frozen source until activation.
- **Default drain policy: cancel-and-drain.** On entering `draining`, new risk-increasing and
  modifying requests for the range are rejected, while cancels and existing fills/expiries continue
  in the source. The controller/source dispatcher cancels all working orders for migrated users
  using the existing deterministic cancel keys, waits for terminal acknowledgements and
  releases, and resolves pending outbox/quarantine/amend/cancel races. This makes the migrated
  user engine-clean and bounds the freeze. An optional `block` policy lets orders complete
  naturally or be cancelled by their owners; it is bounded by a timeout and is intended for users
  that must not have orders cancelled. A **quarantined/unknown order** always blocks migration
  until the operator reconciles it (`Quarantined`/`Unknown` with retained hold cannot be exported
  safely).
- **No open-order handoff in v1.** Live engine orders are drained; the engine event log is
  consumed through their terminal lifecycle events before the fence. The target therefore never
  receives a live engine order, and old engine sequence bindings never need a live cutover.
- **Shadow + fenced export/import.** Target staging is chunked and resumable in the target's
  `LedgerStore`; bounded shadow-apply batches populate an invisible overlay, and the final
  `FinalizeMigrationImport` is the single atomic visibility point after the source is fenced and
  all chunks/digest are present (E4).
- **Deterministic resequencing.** Source row ids/sequence fields are preserved in the export
  bundle for verification, but target history is re-sequenced into a fresh target block so
  target `seq`/terminal-retention indexes remain valid and post-import writes are strictly newer.
- **Point of no return = target activation.** Before target activation commits, abort/revert
  unfreezes the source and deletes staging. After target activation commits, the controller must
  complete catalog publication; rolling back after target writes requires a reverse migration,
  never flipping the catalog back to a divergent source.
- **No move of reference state.** Target gets current family reference config/epochs from the
  control plane/source snapshot and validates equality before import; only user-scoped rows move.

### 5.2 Migration state machine

```mermaid
stateDiagram-v2
    [*] --> Planned
    Planned --> Preparing: create migration record; allocate/prepare target shard
    Preparing --> Draining: target ready; source range enters draining (reject new risk)
    Draining --> Fenced: drained; FreezeRange(E+1) committed; barrier captured
    Draining --> Aborting: timeout/operator abort/unrecoverable drain blocker
    Fenced --> Exporting: stream filtered user bundle at barrier
    Exporting --> Importing: manifest+chunks staged on target (retryable)
    Importing --> Verified: ApplyMigrationImportBatch + FinalizeMigrationImport; digest/invariants match
    Importing --> Aborting: digest/invariant mismatch/import failure
    Verified --> Activating: ActivateRange(E+1) committed on target
    Activating --> CuttingOver: catalog publishes owner=target, range_epoch=E+1
    CuttingOver --> Active: routers/workers refresh; target serves writes
    Active --> Cleaning: source ReleaseRange + retain bundle/audit
    Cleaning --> [*]: retention elapsed; retire/delete empty source
    Aborting --> [*]: UnfreezeRange on source; drop staging on target
```

For a migration into an existing target shard (merge), `target` may already be active for other
ranges; only the `shadow` state for the imported range is added, and `ActivateRange` enables that
range. For a split, a new shard is bootstrapped with reference state first. A migration into a
single-cell target is padded with its existing config.

### 5.3 Step-by-step protocol

| Step | Actor | Action | Durable check / crash behavior |
|---|---|---|---|
| 1. Preflight | Planner/controller | Validate range ownership, target capacity, no overlapping migration, target release compatible, reserved IDs excluded, migration plan stored in catalog (`Planned`). | Catalog write is the recovery anchor; no shard writes yet. |
| 2. Prepare target | Controller/operator | Create new shard cell (3 voters, empty WAL, unique data dir/generation) or select existing target; bootstrap `SetShardConfig {role: shadow, pending_ranges}`; sync reference state (instruments/contracts/policies/checkpoints/mark/funding/settlement records/target gates) from control plane/current source snapshot with epoch markers; verify reference digest. | Reference sync commands idempotent by epoch; target rejects user rows until import. Crash resumes from `Preparing`. |
| 3. Drain source | Source shard + dispatcher/BFF | `BeginMigration`/`SetRangeState(Draining)` committed on source for the range (new Place/Amend/conditional rejected `RangeMigrating`; cancels and reduce-only/reduce-position requests allowed; new risk blocked; bridge/transfer initiation blocked). Source dispatcher (ledger-side, never a BFF pod) claims/drives cancels for all working orders with deterministic keys; waits for terminal events, outbox Done/Dead, leases expired/released, no `active_liquidations`/`active_adls`/prepared ADL or backstop orders, no incomplete funding sweep affecting the range, no pending bridge/cross-shard transfer, no quarantine, no pending non-order hold/withdrawal/suspense/external operation, and **no incomplete `FillCompletion`/`PostingReceipt` whose user/order is in the range** (a half-applied cross-shard fill blocks the move until the missing side applies or an audited compensating posting is committed). It records a **drain watermark** per target: the maximum engine sequence of every terminal event (fill/cancel/reject/amend ack) for the drained orders; fence requires the router journal's applied cursor for that target to be at or after that watermark. Any BFF replica serving the user maps the rejection to retryable 503/423 with `Retry-After`, keeps pending intents durable in the ledger, and exposes migration status to the UI/console. | Every command is in the source Raft log; if source leader dies, new leader resumes; leases expire/reclaim. Crash resumes `Draining`. If blocked, `Aborting` unfreezes source. BFF pod loss/scale-down changes nothing: BFFs are stateless and any replica can answer status. |
| 4. Fence & barrier | Source shard | When drained (including the drain watermark and no incomplete posting for the range), commit `FreezeRange {migration_id, range, epoch:E+1}`. Source rejects all ordinary mutations for the range (`RangeMigrating`/`StaleEpoch`) including new cancels (none should remain); reads still served at barrier seq. Record `source_barrier_seq` and capture per-target `barrier_cursors` (current applied engine cursors for every family target) from the router control journal, target gate status, and the exact fence epoch `E+1`. **Pin the journal from the barrier cursor** (`PinJournal { migration_id, from_cursor }`) so retention cannot prune pages needed until activation/cleanup; the pin is released on activation completion or abort. Engine-event postings for other users on the same shard continue; a posting for the fenced range is rejected with a fatal range error that closes the target rather than silently dropping state (R9). | Fence is replicated and requires quorum. If source loses quorum, migration stalls; target is not activated. Abort before activation: `UnfreezeRange` restores active serving at a **new** epoch (`E+2`), never reusing `E+1` (E8). BFF/edge catalog refresh after cutover; private streams resync/reconnect. |
| 5. Export | Source leader/tool | Produce `ExportManifest { migration_id, family_id, source_shard, generation, range, source_barrier_seq, fence_epoch, row_counts, logical_digest, reference_digest, chunks }`; stream chunks filtered by user range (accounts/holds/orders/positions/records/keys/records; no live orders). For large ranges, a pre-copy at an earlier seq is allowed during drain; final export/delta at the barrier is authoritative. | Export is read-only at a consistent snapshot/checkpoint (`LedgerStore` snapshot for scale; filtered state copy for small cells). Manifest/digest retained; retry produces identical bundle/digest for the same barrier. |
| 6. Stage import | Target shard | Controller streams chunks to `ImportMigrationChunk { migration_id, chunk_index, chunk_count, rows, crc }`; target stores them in `MigrationStaging` keyed by migration id, invisible to reads/writes and excluded from active indexes; duplicates skip by chunk index/CRC; conflicts reject. Chunks bounded (e.g. ≤1000 rows or ≤4 MiB); total staging is bounded by `max_staging_bytes` and stored in the target's `LedgerStore` (disk) for large ranges, not only heap. | Staging is in the target Raft log/snapshot; crash/controller retry resumes from next missing chunk. `Abort` deletes staging. |
| 7. Apply import | Target shard | Once `row_counts`/chunks are present, submit bounded `ApplyMigrationImportBatch { migration_id, chunk_index, rows, ... }` commands that write into a **shadow overlay** (invisible to reads, indexes, risk scans, outbox claims and router queries) with deterministic resequencing; each batch is idempotent by `(migration_id, chunk_index)` and validated against the manifest. After all batches, submit `FinalizeMigrationImport { migration_id, range, source_shard, source_generation, fence_epoch:E+1, expected_logical_digest, barrier_cursors, target_start_seq }`, a small atomic entry that validates counts/digest, installs terminal bindings/dedupe, sets `barrier_cursors` for all family targets, initializes derived indexes, sets range state `shadow-ready` at epoch `E+1` and records `import_seq`. | Each batch is atomic and crash-safe; a failed batch leaves the shadow overlay unchanged; retries skip by chunk index. `Finalize` is the single visibility/validation point; duplicate finalize returns the same status; different payload conflicts. `Abort` drops the overlay/staging. |
| 8. Verify | Controller/operator | Compare source export digest vs target post-import logical digest (same canonical encoding with source sequence fields retained for the logical digest), check per-shard invariants: zero-sum per asset, non-negative user buckets, holds/positions reconcile, no open orders/outbox/pending work, permissions/ids, reference state/epoch equality, barrier cursors match all targets. Optionally run `ledger-probe`/per-product reconcile. | Failure → `Aborting` (target staging/shadow dropped, source unfrozen). No epoch/catalog cutover yet. |
| 9. Activate target | Controller | Commit `ActivateRange { migration_id, range, epoch:E+1 }` on target. Target adds the range to its active owned ranges (accepts ordinary writes with route stamp epoch `E+1`/catalog). Activation first verifies the journal-applied cursor for every family target is at or after the barrier/drain watermark and that **no journaled posting for the migrating range exists between barrier and activation**; any such posting is a fatal `FencedRangePosting` that aborts/compensates before activation. Existing target users are unaffected. | Activation is idempotent by migration/epoch. Crash before commit retries; after commit controller must finish catalog publish (target already active, source fenced). |
| 10. Publish catalog | Control plane | Update catalog: range owner = target, generation, `range_epoch = E+1`, `catalog_epoch = E+2`, migration phase `CuttingOver/Active`. BFF pods, edge routes, routers and workers reload by monotonic revision/epoch and re-route; BFF local caches keyed by the old route tuple are dropped; private streams carry the new route and send `RESYNC`+fresh `SNAPSHOT` (or close 1012 for reconnect) when their route epoch is superseded; source range state becomes `released-pending`/`fenced`. BFF shards themselves have no state to update: only the edge/BFF catalog and Deployment routing may change. | Catalog write is authoritative. Crash after target activation but before catalog publish leaves source rejecting `RangeMigrating` and target maybe accepting only direct epoch-E+1 admin/retry requests; controller retries publish. No old writes are accepted; BFF retries idempotently with the same client key; pending intents stay ledger-side. |
| 11. Resume & cleanup | Target/source/controller | Target serves range; router/workers refresh bindings/cursors/gates; source commits `ReleaseRange { migration_id, range, epoch }` after cutover audit: removes user-scoped rows for the range (or archives them per retention), marks tombstones/expiring bindings, keeps reference state. Retain export bundle, audit record, source snapshot/WAL until retention expires; then compact/delete empty retired shard data dir and remove catalog shard. BFF/edge route changes for a user range are just stateless Deployment/backing-Service updates; old BFF pods drain sockets and can be scaled to zero/removed without a state migration. | Cleanup is idempotent and deferred; a source with remaining ranges stays active for them. Deletion waits for retention and projector reconciliation of affected clearing/insurance/transfer records. |

#### 5.3.1 Ordering and fencing notes

- **Epoch arithmetic:** catalog starts with range epoch `E`; migration reserves `E+1` for the new
  ownership. Source `FreezeRange` records `fence_epoch = E+1` and rejects mutations for the range
  whose route stamp `range_epoch < E+1` (and all ordinary writes while fenced). Target
  `ActivateRange` records `active_from_epoch = E+1`. The catalog entry publishes with
  `range_epoch = E+1`. A stale client with epoch `E` routes to the old shard and is rejected; a
  retry after refresh routes to the target with `E+1`. A client that caches a catalog pointing at
  the source is also rejected after fence until refresh; no target write requires the catalog to
  be published first because the target is already active.
- **Abort/retry epoch (E8):** an abort before activation commits `UnfreezeRange { epoch: E+2 }`
  and bumps `catalog_epoch`; the source serves again at `E+2`, and `E+1` is never published or
  reused. A retried migration gets a new `migration_id` and reserves an epoch greater than any
  epoch ever observed (the catalog's `next_range_epoch` counter is authoritative). Every stamp
  from the failed attempt is stale instead of ambiguously valid.
- **Catalog publication is not the fence.** Shard-replicated state is the safety authority; the
  catalog is the routing directory. Recovery always inspects shard migration state when catalog
  and shard disagree.
- **Migration state reads:** each shard exposes `migration_status:<id>` and `shard_status`
  (owned ranges, roles, epochs, barriers, staging progress); the controller stores its plan in the
  catalog and reconciles by querying shards. Admin commands are idempotent and reject conflicting
  payloads (`MigrationConflict`).
- **Prepared risk orders block fence (R9):** coordinator-prepared ADL/backstop orders and held/
  non-claimable liquidation IOC outbox rows count as drain blockers; they must be cancelled
  idempotently and released before `FreezeRange` (the R9 note on coordinator-prepared decisions
  is explicit in §5.4).
- **Posting vs terminal-settlement ordering (R10):** for any order whose hold lives on a shard,
  ordered engine-event postings for that order must be serialized relative to dispatcher terminal
  settlement (`CancelOrder`/`RejectOrder`/`ConfirmAmend` or product equivalents) on that same
  shard. The engine-event stream is ordered per target; the BFF/dispatcher settlement response is
  not a substitute for waiting for the ordered terminal event. A posting arriving for an already
  terminal/late-filled order must consume the remaining hold and then bounded available collateral
  as the per-product contract defines (never negative, never silently dropped or rejected);
  per-product state-transition matrices and randomized interleaving tests are required (§7.5).

#### 5.3.2 Command matrix for `draining` and `fenced` ranges (R9)

The state machine enforces per-user range ownership, not shard-wide freezes, so other ranges on
the same shard keep serving. The matrix below is normative for new commands; BFF/edge mapping is
shown so retry behavior is uniform.

| Command class | `draining` range | `fenced` range | BFF/edge behavior |
|---|---|---|---|
| Place / Amend / conditional / new risk-increasing order | Reject `RangeMigrating` (or product-specific close-only code) | Reject `RangeMigrating`/`StaleEpoch` | Retryable 503/423 `Retry-After`; never consume client idempotency; UI shows migration. |
| Cancel existing working order / reduce-only / reduce position | Allowed (source dispatcher also drives drains) | Reject `RangeMigrating` (none should remain after drain); a late cancel retries after activation | Map to retryable 503/423; pending cancel intent remains durable. |
| Engine event / `Apply*Postings` / `Apply*Events` / lifecycle posting | Applied only for users of other active ranges; postings for draining range allowed only for already-live orders; a posting for an unexpected fenced-range user fails with fatal `FencedRangePosting` that closes the target rather than being dropped | Reject fatal `FencedRangePosting` (target close-only/systemic alert) | Not applicable to BFF; router/coordinator alerts and operator reconciliation. |
| Bridge leg / cross-shard transfer send/receive | No pending transfers may remain at fence; receive for an unowned/migrating user returns `WrongShard`/`RangeMigrating` and coordinator refreshes/drains | Reject `WrongShard`/`FencedRange` | Coordinator/workers retry after catalog refresh; user sees transfer pending/retryable. |
| Funding/expiry/risk broadcast and local paging | Continue for contract/funding state; user positions in range have no pending sweep/active liquidation/`Settling` blocker at fence | Admin/reference status reads allowed; ordinary local mutations rejected except admin migration/cleanup | BFF maps risk/phase reads to retryable status when unavailable; no user write. |
| Transfer receive/insurance paired postings | Allowed only if already in-flight and not for fenced range; blocked by drain policy in v1 | Rejected unless explicit migration/admin compensation command with audit | Coordinator handles retry/abort; never auto-retries into a fenced shard. |
| Migration admin (`FreezeRange`/`Import`/`Activate`/`Release`/`Abort`/`Unfreeze`) | Allowed to controller only | Allowed to controller/operator only | Not exposed by user BFF routes; operator/control-plane auth only. |
| Reads (user state/history) | Serve from source at barrier seq; BFF returns route stamp | Serve read-only from frozen source until activation/catalog publish; BFF detects route change and resyncs/refreshes | Reads may briefly lag; history cursor crossing cutover receives `stale_cursor`/resync (§6.12); no write. |

### 5.4 Per-product drain blockers and gates

A range is not fenced until all of these hold:

| Product | Must be resolved before `FreezeRange` |
|---|---|
| Spot | No working/partially filled orders in range; no Pending/Quarantined outbox records or active leases; no non-order hold/withdrawal/suspense/external operation pending; no open `CancelIntent`/amend race; no pending bridge/transfer records for the user (if spot user is bridge source/escrow side, transfer must complete/fail or escrow pinned range cannot migrate); all terminal fills/cancels applied to cursor; no incomplete `FillCompletion`/`PostingReceipt` for the user's orders. |
| Perp | No working orders/active leases/quarantined outbox; no pending/triggered conditionals (cancel them and release holds); no `active_liquidations`/`active_adls`/`PositionState::Liquidating` orders; no coordinator-prepared ADL/backstop/liquidation orders or held/non-claimable IOC outbox rows (cancel idempotently and release); no incomplete funding sweep covering the user's positions (complete sweep epoch or wait for `EndFundingSweep`); no pending bridge transfers or cross-shard transfers; no `BridgeTransfer` in a non-terminal stage; no incomplete `FillCompletion`/`PostingReceipt` for the user's orders. Open positions are allowed and move. |
| Options | No working orders/leases/quarantines; no pending bridge/cross-shard transfers; no contract in `Settling`/mid-`SettleExpiryBatch` touching the user's position (coordinate with expiry worker; settle or wait until the contract is `Settled`/`Delisted` or the user's row is settled); pending risk decisions (`margin_decisions`/`liquidation_decisions`) resolved; no incomplete `FillCompletion`/`PostingReceipt` for the user's orders. Open long/short positions are allowed and move; risk checkpoint/epoch is reference state. |
| All | Source range not close-only blocked by an external incident; drain watermark per target is applied by the router journal; journal pin from the barrier is held; target reference state epoch/digest matches; no incomplete `FillCompletion`/`PostingReceipt` touching the range; target capacity below envelope; no conflicting migration. |

A **blocked migration** is visible with per-blocker counts (open orders, pending outbox,
quarantined, active liquidation, funding sweep epoch, settling contracts, pending transfers,
incomplete postings, non-order holds) and never silently skips a row. Blockers are complete for
both data-loss and lost-value risks: non-order holds/withdrawals/suspense and incomplete
cross-shard postings block the move rather than being exported (E5). Blockers are re-evaluated
continuously: a funding sweep/expiry starting during drain pauses the fence (it is not an abort)
until it completes or is excluded; an operator sees the new blocker and the migration remains
`Draining`. The drain timeout is configurable; on timeout the operator chooses `abort` or extend.

### 5.5 Import bundle, staging and resequencing

The export bundle is product-specific (`MigrationBundleV1` in each ledger's wire/snapshot
namespace) but follows a common envelope:

```json
{
  "migrationId": "mig-2026-12-17-0001",
  "familyId": 7,
  "product": "perp",
  "sourceShard": 0,
  "sourceGeneration": 1,
  "range": {"fromUser": 250000, "toUser": 500000},
  "sourceBarrierSeq": 918233,
  "fenceEpoch": 18,
  "referenceDigest": "blake3:…",
  "logicalDigest": "blake3:…",
  "rowCounts": {"accounts": 2400, "holds": 0, "positions": 310, "orders": 54, "decisions": 3, "bindings": 54},
  "barrierCursors": [
    {"target": 10, "engineId": 10, "cursor": {"logIndex": 77211, "ordinal": 4}}
  ],
  "chunks": 4,
  "productData": {
    "accounts": [{"user": 250001, "asset": 3, "available": "…", "held": "…"}],
    "holds": [],
    "positions": [{"user": 250001, "instrument": 2, "size": "…", "entryPrice": "…", "margin": "…"}],
    "orders": [{"id": "…", "user": 250001, "state": "cancelled", "createdSeq": "…"}],
    "clientKeys": [{"user": 250001, "key": "…", "orderId": "…"}],
    "dedupe": [{"kind": "fill", "event": {"logIndex": 77001, "ordinal": 1}}],
    "terminalBindings": [{"target": 10, "engineSequence": 144102, "orderId": "…", "user": 250001}]
  }
}
```

Rules:

1. **Canonical order & digest:** rows are sorted by their canonical keys before streaming and
   encoded with a versioned deterministic binary encoding (fixed-width integers, no floats, sorted
   maps; e.g. postcard/BCS); the logical digest covers the canonical bundle with original source
   ids/seqs (so source and target can compare without remapping). Row counts and chunk CRCs are
   checked before applying/finalizing.
2. **Staging:** `ImportMigrationChunk` stores rows in a namespaced staging area with a
   `(migration_id, chunk_index)` idempotency key. Staging rows are never visible to reads,
   indexes, risk scans, outbox claims or router queries; large-range staging is persisted in
   `LedgerStore` under a staging prefix with a byte cap (`max_staging_bytes`), not only heap.
   Snapshots include staging so a target restart mid-import resumes; abort drops it.
3. **Staged apply and atomic finalize (E4):** `ApplyMigrationImportBatch` writes each chunk into a
   shadow overlay (invisible to reads/indexes/risk/outbox/router) in bounded Raft entries,
   idempotent by `(migration_id, chunk_index)`. `FinalizeMigrationImport` validates all
   chunks/digest, reference digest and barrier cursors, then atomically flips the shadow into live
   state, installs derived indexes, and writes migration state. It also records
   `target_start_seq`/`import_seq`. A single giant commit entry is not required and is explicitly
   avoided for large ranges; small cells may still use one combined commit if within bounds.
4. **Resequencing:** target assigns imported rows new target `seq` values in ascending original
   `(source_seq, id)` order from its `next_seq` block, preserving ordering among the user's rows
   and making them older than all post-import commands. References inside the bundle (hold→order,
   outbox→order, sequence bindings, decision→order, fill→order) are remapped consistently. The
   source `created_seq`/`updated_seq` are not used as target integers after import; the original
   values remain in the retained export/audit bundle. `terminal_watermark` on target resets to 0;
   derived retention indexes are rebuilt. Cross-shard completion records that reference source
   seq are keyed by `(source_shard, generation, seq)` and are not remapped.
5. **Reference state:** target validates instruments/contracts/policies/checkpoints/mark/funding/
   settlement records/target gates against the source/reference digest before commit; missing or
   newer reference epochs block. Reference rows are not included in the user digest.
6. **Bindings/dedupe/cursors:** no live order bindings exist; retained terminal bindings and
   user-scoped fill/settlement dedupe rows move so post-import duplicate retries/late replays
   cannot double-apply. Every family target's barrier cursor is installed on target so the router
   sees all shards at the same page boundary. The router journal is pinned from the barrier
   (`PinJournal`, E3) until activation/cleanup; a shard prunes bindings only below the minimum
   binding watermark reported by every router. After activation, new bindings on target carry the
   target shard/generation; source bindings for migrated users are tombstoned/retained until that
   watermark prunes them.
7. **Read-your-writes:** `FinalizeMigrationImport` returns `import_seq`; BFF/controller records it
   as the target barrier. A client that had a source barrier must drop it after catalog refresh;
   target reads wait for at least `import_seq`.

### 5.6 Crash, partition, rollback and reverse migration

| Failure | Behavior |
|---|---|
| Controller crash in any phase | Restart reads catalog migration record + queries `migration_status` on source/target; reissues idempotent commands from the last committed phase. `Planned`/`Preparing`/`Draining`/`Fenced`/`Exporting`/`Importing`/`Verified` before activation can abort cleanly. |
| Source leader/voter failure during drain/fence | Raft elects a new leader and resumes; replicated leases expire/reclaim; barrier/cursors read from new leader. If quorum is lost, the controller cannot commit fence/activation; migration stalls and alerts, with no target activation. |
| Source crash after fence | Source is frozen in replicated log; reads continue from quorum; target not activated until controller has verified import. If source cannot recover before activation, operator may abort once quorum returns (unfreeze) or rebuild from backup; never activate without fence committed. |
| Target crash during staging/import | Staging and the shadow overlay are replicated; retry missing batches by index; `FinalizeMigrationImport` is atomic. A finalized import is never half-applied. |
| Crash between target activation and catalog publish | Target is active at `E+1`, source is fenced; no old writes can be accepted. Controller retries catalog publish; BFFs with old catalog receive `RangeMigrating` from source and refresh/retry. Operator never rolls catalog back to source. |
| Network partition controller↔shard | Admin commands retry until acknowledged; catalog is updated only after activation ack; shards enforce state locally, so a stale catalog cannot create two writers. |
| Client in-flight at fence | Old shard rejects with `RangeMigrating`/`StaleEpoch`; BFF refreshes catalog and retries with the same client key. Because all working orders were drained, no open-order operation is lost; a retry to target finds the imported client key or applies once after activation. |
| Abort before activation | Allowed from `Draining`/`Fenced`/`Exporting`/`Importing`/`Verified`: controller commits `AbortMigration`/`UnfreezeRange { epoch: E+2 }` on source (restores active service at a **new** epoch, never reusing `E+1`; E8), `DropMigrationImport` on target, releases the journal pin, clears catalog migration, retains audit; target shadow/staging deleted. |
| Rollback after target activation | **Not allowed.** If catalog publish fails, complete forward. If a post-cutover defect requires returning users, run a reverse migration using the target as source and the old source (or a fresh shard) as target, with a new migration id/epoch. |
| Source/target shard partition from each other | They never talk directly; controller orchestrates all state transitions. Partition only stalls the controller; no split brain because source fence/target activation are single-Raft commands. |
| Crash during cleanup | `ReleaseRange` is idempotent; already-removed rows are skipped; retention/audit record prevents premature shard deletion. |

### 5.7 Post-migration cleanup and retention

- After catalog publish and target serving, source commits `ReleaseRange`: removes/archives the
  migrated range's user-scoped rows (accounts, holds, orders, positions, keys, history, bindings,
  dedupe; any cross-shard completion record still needed is retained in a compact tombstone/audit
  table). Reference state, target gates and shared indexes remain for the source's remaining users.
  `PostingReceipt`s are retained on the applying shard (not moved) while referenced by an open
  `FillCompletion` or audit record (E14); the journal pin from the barrier is released only after
  cleanup is confirmed (E3).
- Retain the export bundle digest/manifest, migration audit record, source snapshot/WAL and cutover
  metadata for a configurable retention window (default 7 days minimum, 30 days recommended)
  after projector reconciliation of affected clearing/insurance/transfer records. The retained
  bundle is checksummed and access-controlled.
- **Decommission an empty shard only after internal balances are swept (E6):** clearing must be
  zero (or its claims explicitly assigned), insurance sub-pools are moved by receipt-proofed
  `DebitInsurance`/`CreditInsurance` transfers, fee/external balances are swept by treasury
  withdrawal/transfer, suspense/unknown rows are reconciled, and bad-debt claims are assigned to
  the family claim account. `DecommissionShard` records the final `(seq, digest, balances)` and is
  idempotent; the shard is marked `retired` only after the projector confirms the family sums.
  Never delete a shard with a non-zero internal balance, an open `FillCompletion`, or a retained
  receipt still referenced by audit. Never reuse its `shard_id` with retained data; a new group
  gets a new generation/id.
- When a source shard owns no ranges, stop dispatchers/ingesters for it, keep its PVC/backup until
  retention, then delete the StatefulSet/PVC and remove it from the catalog after
  `DecommissionShard` succeeds.
- Terminal history pruning continues per shard under existing caps/archive; migrated users'
  pruned terminal rows are archived like local rows.

---

## 6. Cross-shard operations

### 6.1 Deposits, withdrawals, fees and external boundary

- A user's `Deposit`/`Withdraw` runs on the user's owning shard for the product (for spot, the
  spot shard; for the risk ledgers, collateral enters only through the bridge, not direct user
  deposits unless the deployment exposes collateral credit).
- Each shard has its own `External` boundary and `Fee` account; per-shard books stay zero-sum.
  The projector sums `External`/`Fee` across shards for global custody/revenue reporting.
- Idempotency key includes the user for `seen_external` in sharded mode; retry after a user move
  is checked on the target. A global external transaction ID cannot be ambiguous across users:
  bridge refs are namespaced under `BRIDGE_REF_NAMESPACE` and tied to deterministic transfer ids.
- Withdrawals that require risk/debt checks (e.g. perp/options withdraw through bridge) remain
  routed through the bridge and the user's risk shard so liability/backing gates apply.

### 6.2 Collateral bridge (spot ↔ perp/options) with sharding

The existing bridge worker (`shared/ledger-kit/src/bridge.rs`) has one spot address, one escrow
user and one asset per worker; the risk ledger stores `BridgeTransfer` records. Under sharding:

1. **Escrow pinning:** each risk family's escrow user is a reserved spot `UserId` pinned in the
   spot catalog to one designated **escrow shard** (generation recorded). It never migrates.
2. **User transfer record:** `BeginBridgeTransfer` is submitted to the user's owning risk shard
   (resolved by user). The transfer id is deterministic per `(family,user,client_id)` and stored
   in that shard's `bridge_transfers`/`transfers` table.
3. **Family bridge coordinator:** a stateless lease-elected worker (or per-shard workers with a
   shared locked page) reads pending transfers from **every** risk shard (paged index), and for
   each transfer:
   - `Deposit`: spot `Withdraw(user)` on the user's **spot shard** (resolved via spot catalog),
     then spot `Deposit(escrow_user)` on the **pinned escrow shard**, then
     `CreditCollateral(user)` on the user's risk shard; stage transitions
     `Pending → SpotSourceApplied → SpotDestinationApplied → Complete`.
   - `Withdraw`: `DebitCollateral(user)` on the user's risk shard, then spot
     `Withdraw(escrow_user)` on the escrow shard, then spot `Deposit(user)` on the user's spot
     shard; reverse stage order as existing.
   - Every spot leg uses the deterministic external ref and is idempotent on its shard; every risk
     leg is idempotent by `transfer_id`. If the user's spot range moves mid-transfer, the catalog
     refresh re-resolves the user shard; a committed prior leg is found by `seen_external` after
     state import, and a not-yet-executed leg runs on the new shard. Pending bridge transfers block
     a migration by default (§5.4); if allowed to proceed, both legs' dedupe/records move with the
     user and the coordinator retries with catalog resolution.
4. **Family backing observation:** the coordinator sums `bridge_liability(asset)` across all risk
   shards (each shard's user collateral) and reads the escrow account on the pinned spot shard.
   It broadcasts the appended `SetBridgeBackingObservation` variant with `{asset, spot_escrow,
   liability, backed, observation_epoch, observed_at_ms}` to every risk shard (the existing
   `SetBridgeBacking` variant is not mutated in place; §7.1/§7.2). Each shard stores the latest
   observation and rejects new
   risk-increasing `Place/Amend` with `bridge_not_backed` when unbacked or stale (fail closed;
   reduce-only/cancels allowed). A single risk shard in one-cell mode keeps today's behavior.
5. **Per-shard liability:** each risk shard's `bridge_liability` is local; the family total is the
   sum. Rebalancing is not needed for escrow (single pinned balance), only the observation sum.

### 6.3 Transfers between users in different shards

Existing `Transfer { from, to, asset, amount }` is same-shard only and has no idempotency key.
Add a durable coordinator saga using per-shard clearing and idempotent records (no 2PC); do not
silently reuse the same-shard transfer path for cross-shard movements (R11):

States: `Pending → ReservedSource → Sent → Received → Completed`, with `Aborted` from before
`Sent`. Each state transition is **one atomic Raft entry** on its shard; `AbortCrossShardTransfer`
is rejected by the state machine after `Sent` (not only by the coordinator); `Begin` is idempotent
by `transfer_id` including payload equality (same id with different `to`/amount/asset returns
`TransferConflict`).

1. BFF/transfer worker (or ledger coordinator — not a BFF owner) resolves `from` and `to` shards
   from the catalog (same family); if same shard, use existing atomic `Transfer` (a new idempotent
   variant for the BFF path is recommended). BFF failures do not affect the saga because the
   transfer record is ledger-side.
2. `BeginCrossShardTransfer { transfer_id, from, to, asset, amount, target_shard,
   target_generation, target_range_epoch }` on source: reserves `amount` from `from` available to
   a hold/transfer record (`Pending → ReservedSource`); reject insufficient funds/self
   transfer/invalid amount. Idempotent by `transfer_id` with payload equality check.
3. `SendCrossShardTransfer { transfer_id }` on source: atomically moves the held amount to source
   `Clearing(asset)` (debit user, credit local clearing), records `Sent`, and writes a returnable
   **`SentReceipt { transfer_id, source_family, source_shard, source_generation, source_seq, from,
   to, asset, amount, state: Sent, digest }`** (read key `transfer_receipt:<id>`, retained through
   the completion retention window and exported/frozen if the source range migrates). A crash
   before/after is recovered from the transfer table.
4. `ReceiveCrossShardTransfer { transfer_id, receipt }` on target: validates destination user is
   owned by target (catalog/route) and **verifies the source receipt** against the current catalog:
   source shard/generation is not superseded/fenced, `state == Sent`, `from/to/asset/amount` match
   the receipt digest, and `source_seq` is a committed source entry. The target must never "trust
   the authenticated coordinator" alone (R1): it either verifies a source-signed receipt or reads
   `transfer_receipt:<id>` from the source (or its retained/exported frozen state) and checks the
   same tuple against the catalog generation. On success: debit target `Clearing` / credit `to`
   available, store the receipt with a `Received` record keyed by `transfer_id` (idempotent;
   duplicate returns Received/Completed; same id different payload returns `TransferConflict`).
5. `CompleteCrossShardTransfer { transfer_id, target_shard, target_generation, target_seq,
   target_receipt? }` on source marks Completed and retains a completion/tombstone record through
   the audit retention window (do not delete the source `Sent` clearing entry/tombstone early);
   target retains its completed receipt/record for audit/reconciliation. If `Send` never happened,
   `AbortCrossShardTransfer` releases the source hold; abort after `Sent` is rejected.
6. **Recovery:** coordinator retries steps in order from durable source/target tables; it never
   re-credits target (idempotent `transfer_id`), and source clearing exposure is visible to the
   projector (`Σ user + clearing = 0`). A target shard that no longer owns `to` (migration)
   rejects `WrongShard`; coordinator refreshes catalog and sends `Receive` to the new owner. A
   user with a non-terminal transfer cannot migrate unless the coordinator completes/aborts it
   during drain; both source and target retain the transfer/receipt records for the same
   retention window (R11). If a user migrates after `Received` but before `Completed` (where the
   drain allowed a terminal-only record move), the received record/receipt moves with the user;
   `Complete` resolves the current owner from the catalog and binds the completion to the
   record's `(shard, generation, seq)` chain (E13). Latency: source send + target receive +
   completion; user-visible transfer is pending until `Completed` (BFF polls the status URL on any
   stateless replica, like intents).

This is the explicit coordinator/clearing transfer deferred in `#43`; internal user-to-user value
movement is never silently netted. The same verifiable-receipt proof pattern applies to
`DebitInsurance`/`CreditInsurance` (§6.5) and `FillCompletion` retries (§6.4).

### 6.4 Clearing of fills, cross-shard postings, router journal and graded close-only

This section incorporates the debate's R2/R3/R4/R6/R7/R10/R12 corrections. Nothing here depends on
the order-system BFF: BFF pods are stateless front-ends, never the router, dispatcher or completion
owner.

- **Router control group (R2/R6).** Add a small replicated **per-family router control group**
  (a small Raft group, not one per target/contract, managed by the operator as part of the
  `LedgerFamily`; alternative: a per-target journal in the existing family control state). It owns
  the durable **per-target ingest journal**: consumed engine pages, each target's stream cursor,
  and a `FillCompletion` record per cross-shard fill:
  `FillCompletion { fill_key, target, taker_order/user/shard/generation, maker_order/user/shard/
  generation, taker_applied_seq, maker_applied_seq, state }`. A lease-elected router process
  consumes each engine target stream once, appends a journal entry per page (with the per-shard
  postings derived from binding logs), then returns; a new router leader resumes from the journal,
  not from an in-memory cursor. Read keys: `fill_completion:<target>:<log_index>:<ordinal>`,
  `target_ingest_cursor:<target>`, and per-shard `posting_receipt:<fill_key>:<role>` (below).
  Repair/reopen reads these replicated records, never a best-effort log or the asynchronous
  projector.
- **Per-shard apply from the journal (R6/R7).** Each owning shard has a per-target applied-page
  watermark and applies journaled pages containing its local work forward in order; a down/slow
  shard catches up from the journal later without blocking the engine stream or other shards. The
  router does **not** send a mandatory empty `Apply*Postings` page to every uninvolved shard:
  watermark advances piggyback on the next real posting/command, or coalesce into a bounded
  `AdvanceCursor` batch when lag approaches the journal retention bound. This removes the S×T
  empty-cursor replicated-write tax (R7) and the false "one shard down stalls all healthy shards"
  behavior. Journal retention is sized to at least `max(engine retained window, shard-outage
  catch-up SLO, active migration pin window)` with per-shard lag alerts; an active migration pins
  pages from its barrier (below); only if the journal cannot retain a lagging shard's backlog does
  risk entry for orders on that lagging shard (or a systemic breach) close. A shard that is down
  still keeps its users' balances safe; its users cannot spend unsettled held funds until its
  pages apply.
  - **Honest availability boundary:** the per-target router still consumes the engine stream in
    order once; a router/control-group quorum loss stalls that target's ingestion globally until
    leadership recovers. "Other shards continue" applies to unrelated targets and to healthy
    shards' processing of already-journaled pages, not to a new page while a shard is merely slow
    (the journal decouples that case) or to a target whose router control group has no quorum.
- **Journal pin and activation gate (E3).** A migration pins the journal from its barrier cursor
  (`PinJournal { migration_id, from_cursor }`) until activation cleanup or abort, so retention
  cannot prune pages the target or audit still needs. Before `ActivateRange`, the target/controller
  verifies (a) the journal-applied cursor for every family target is at/after the drain watermark
  and barrier, and (b) no journaled posting for the migrating range exists between barrier and
  activation; any such posting is a fatal `FencedRangePosting` and the migration aborts or
  compensates before activation. The pin is released by `ReleaseRange` or abort; a long-lived pin
  is capped by the journal capacity and alerts before eviction.
- **Binding watermark retention (E3).** Shards prune bindings only below the minimum binding
  watermark reported by the router control group for every target; a migration imports terminal
  bindings and tombstones source rows after the router has consumed them, never before.
- **Per-page classification (R4).** The router resolves each event by `(target, engine_sequence)`
  from the shards' binding logs (perp `RouterBinding`/`bindings_page` exists; spot/options gain
  equivalent binding logs) and classifies:
  - both taker and maker in the same shard → one `ApplyEngineEvents`/`ApplyPerpEvents`/
    `ApplyOptionEvents` page on that shard (atomic two-sided fill, as today).
  - taker/maker in different shards → one **posting** per shard with that user's role/fee/side,
    fee asset/role (`Quote` vs `Received` policy), and local order sequence; perp already has
    `ApplyPerpPostings { target, engine_id, cursor, postings }`; spot/options gain
    `ApplySpotPostings`/`ApplyOptionPostings` with the same pre-validation and idempotent
    `(event_id, role/order)` semantics. Each side consumes its local pre-trade hold and posts its
    asset legs/fees against `Clearing` + `Fee` locally.
  - lifecycle events for non-fill kinds route to the owning order's shard as a single-side posting
    (existing perp behavior); updated/amended sequences resolve via the binding log with the
    existing bind-grace retry.
- **Shared posting validation contract (R4).** Spot/options posting commands are net-new, not a
  mechanical port. Mirror `perp_ledger/src/state.rs::apply_postings`: validate **every** posting in
  a page against a projection before mutating any state; on any validation error reject the whole
  page with explicit error codes (`stale_cursor`, `duplicate_posting`, `unknown_order`,
  `invalid_side_volume`, `order_mismatch`, `fee_asset_mismatch`) without advancing the cursor or
  recording dedupe; on success advance the cursor and record dedupe atomically in one Raft entry.
  Spot's `ApplySpotPostings` uses the existing batch undo journal (`begin/commit/rollback_batch_
  undo`) and extends journaling to new clearing/transfer/completion rows; add `AccountOwner::
  Clearing` (snapshot/canonical-hash bump). Options derives per-side premium/IM/fee/margin checks,
  reduce-only guards, `seen_fills` role keys, order-side resolution and late-fill behavior from
  the current two-sided `apply_fill` so that the sum of two single-side postings equals the
  two-sided invariant; property tests must prove this across randomized fills and fee policies
  (R4/R12). Local `Fee` may go negative for maker rebates; validate only non-negative user buckets
  plus total zero-sum per asset and never add a non-negative internal-`Fee` rule.
- **User-scoped dedupe and receipts (R5/R2).** `seen_fills`/dedupe keys are
  `(user, role/order_id, event_id)` with bounded retention anchored to the target engine cursor
  (spot's unbounded global map becomes bounded; perp's ring gains the user/role index; options
  likewise). Each shard records a readable replicated `PostingReceipt { fill_key, role, order_id,
  user, source_event, applied_seq }` so repair, migration and operator diagnosis can ask "did
  this side apply?" from replicated state. Duplicate event/postings are skipped by dedupe.
  `binding_seq`/`router_seq` is per shard and aggregated by the router; the binding watermark
  prunes local maps. When a new shard/range joins, it imports the journal's barrier cursor for
  every target before activation; router start rejects mixed/uninitialized cursors.
- **Graded close-only and reopen (R3).** A missing/unapplied posting after grace does **not**
  immediately broadcast target-wide close-only. Response is graded:
  1. **Order/user block first:** block risk-increasing entry for the affected orders/users (or
     hold the affected hold amounts) while retrying the missing posting from the journal; cancels
     and reductions continue.
  2. **Escalate to target-wide `SetTargetStatus` close-only on all shards** only on a systemic
     invariant breach (clearing imbalance beyond threshold, unknown/unresolvable binding, journal
     retention lost, or multiple/unbounded missing postings) — operator alert and audit.
  3. **Reopen proof:** operator reopen requires verified `FillCompletion` with both
     `applied_seq`s present, or an explicit audited compensating posting command; never reopen on
     "the laggard probably applied" or after a shard was restored from an older snapshot without
     proof.
  The asynchronous projector still checks `Σ user + clearing = 0` per asset across shards and
  flags incomplete fills, but it is observability/reconciliation only, not the journal of record.
- **Ordering and terminal settlement (R10).** Engine event order is preserved per target; journal
  pages are ordered; same-shard fills atomic; cross-shard sides apply independently but each page
  is idempotent and restart-safe. Ordered postings for an order are serialized against dispatcher
  terminal settlement commands on that order's shard (the dispatcher waits for the ordered
  terminal/amended event, and a posting that arrives for a terminal/late-filled order consumes
  remaining hold + bounded available as the product contract defines, never negative and never
  dropped). Per-product state-transition matrices and randomized interleaving tests are required.
  A cell that is down catches up from the journal once recovered; its users cannot spend held
  funds in the meantime.

### 6.5 Funding sweeps, insurance pools and risk pool rebalancing (perp + options)

- **Global reference broadcast:** the family funding coordinator computes `rate`, `funding_epoch`
  and cumulative `funding_index` once; options expiry/pricer publishes risk checkpoints; perp mark
  publishes `mark_epoch`/checkpoint. The coordinator sends the idempotent reference command
  (`BeginFundingSweep`, `SetMarkCheckpoint`, `SetRiskCheckpoint`, `SetRiskPolicy`,
  `SetContractStatus`) to every active shard with the same epoch/index. Shards store identical
  reference epochs; a shard that misses a broadcast rejects risk decisions with `stale_funding`/
  `stale_mark`/`stale_risk` until it catches up.
- **Perp funding:** each shard executes its own `SettleFundingChunk`s for the same
  `(instrument, funding_epoch, funding_index)` over its local positions, with deterministic
  chunk ids/local cursor, then `EndFundingSweep`. Position `funding_index` settles locally against
  the local `Funding` account and margin, zero-sum per shard. A payer capped at isolated margin
  leaves a local shortfall; `EndFundingSweep` applies the local waterfall (insurance sub-pool →
  ADL clawback/claim → socialized loss) and records a claim; the family coordinator can rebalance
  insurance/clawback across shards. A range cannot migrate while a sweep is incomplete.
- **Insurance pool sub-ledgers:** each shard's `Insurance(pool)` account is part of its local
  chart. `FundInsurance` is routed to a shard or split by the coordinator (operator/seed or fee
  accrual); global pool = sum of shard balances plus any pinned vault. **Paired transfer:**
  `DebitInsurance { transfer_id, pool, asset, amount, target_shard, ... }` on donor debits local
  insurance → local clearing and emits a verifiable `SentReceipt` (same proof requirement as R1);
  `CreditInsurance { transfer_id, pool, asset, amount, source_shard, source_seq, receipt }` on
  recipient validates that receipt against the catalog generation before crediting clearing →
  local insurance; completion record matches them (same idempotency/recovery/retention as §6.3,
  atomic per step, abort only before send). A liquidation/expiry/funding shortfall first uses the local
  sub-pool; if depleted it records a shortfall/claim against clearing and the coordinator draws
  ADL/clawback or reallocates from other shards' surplus. It never blocks the hot decision path
  waiting for another shard, and never lets a user balance go negative. For v1 sharded rollout, a
  family may pre-fund each shard's sub-pool to a target share and rebalance periodically; a pinned
  vault shard is an equivalent alternative (open decision O8).

### 6.6 Perp liquidation and ADL across shards

A position's owner shard is the only shard that can change that user's margin/position/order.
Cross-shard ADL counterparties and insurance/clawback are coordinated with deterministic
`decision_id`s and idempotent per-shard commands:

1. **Decision and local preparation:** `perp-liquidator` reads live marks and scans each shard's
   liquidatable positions (`GetLiquidatable`/risk index is local per shard; family worker pages all
   shards or uses a projection). It submits `StartLiquidationAuction { decision_id, user,
   instrument, position_seq, volume, mark_epoch, mark, ... }` to the owner shard (existing local
   validation/computation of bankruptcy price and IOC volume). For cross-shard ADL, the owner
   shard records the auction/decision in a **Prepared** state and creates the liquidation IOC
   outbox record in a non-claimable (`held`) state (plus local reservation/cap); it does not expose
   the IOC to the dispatcher yet.
2. **Global ADL/backstop preparation:** a family **risk auction coordinator** (stateless,
   lease-elected, idempotent by `decision_id`) reads each shard's `adl_candidates(instrument,
   opposite_side, limit)` read page (derived `adl_index` local; deterministic `(adl_rank,user)`
   ordering), selects counterparties globally by rank until volume is covered (optionally scoped
   to a policy; never double-selects a user), and sends `PrepareAdlOrder { decision_id,
   counterparty_user, instrument, volume, price: bankruptcy_price, mark_epoch, mark, ... }` to
   each counterparty's owning shard. Each shard validates/reserves reduce-only volume and creates
   a held/outbox ADL order (tagged with `decision_id`) and its dispatcher binds it; the
   coordinator waits for bind/sequence confirmations. Residual volume is assigned to the pinned
   backstop shard (`BACKSTOP_USER`) funded by a pre-authorized insurance reservation/transfer.
   If a counterparty shard rejects/does not bind within a deadline, the coordinator cancels the
   prepared order idempotently and falls back to the next candidate/local waterfall.
3. **Activate liquidation:** when the required ADL/backstop orders are bound (or fallback policy
   applies), the coordinator submits `ActivateLiquidation { decision_id }` to the owner shard,
   making the liquidation IOC claimable. The engine matches the IOC against the resting
   bankruptcy-price ADL/backstop orders; the router delivers fills/postings to each owning shard;
   each counterparty shard settles its position/realized PnL locally, owner shard settles the
   liquidated position and liquidation delta, and every posting balances against local clearing.
   Unfilled auction orders are swept after `--risk-order-ttl-ms` via existing risk-order cancel
   paths. If activation/auction is unavailable, the existing local `StartLiquidation`/waterfall
   behavior (`StartLiquidation` compatibility path) applies, with local ADL limited to the owner
   shard and cross-shard deficit handled by the coordinator below.
4. **Deficit waterfall across shards:** if the local insurance sub-pool cannot absorb a deficit
   after an unfilled/failed auction, the owner shard records a frozen shortfall/claim (decision
   record + clearing claim) and returns; it leaves the trader at current equity and never creates
   negative user balances. The coordinator then collects via idempotent commands routed by user:
   `ApplyRiskClawback { decision_id, user, kind: AdlClawback|SocializedLoss, max_amount }` debits
   the user's local margin/available (bounded by what is available; credits local clearing) and
   reports the collected amount; missing/uncollected remainder stays a recorded bad-debt claim.
   The projector verifies global zero-sum/claims; stuck claims alert. While a position is in
   `Liquidating` or has active auction/ADL orders, its range is not migratable.
5. **First sharded release option:** if cross-shard engine-order ADL cannot be enabled in time,
   the fallback (local ADL + global insurance/backstop + clawback coordinator) is still sound
   because each shard's books and the trader's settlement remain local; it must be an explicit
   policy flag and acceptance gate, not a silent divergence.

### 6.7 Options expiry, settlement and risk close across shards

- **Family expiry coordinator:** the `options-expiry` worker (one lease per family) drives
  `Trading → CloseOnly → ExpiryHalt → Settling → Settled → Delisted` across all shards by
  broadcasting the immutable contract status/phase. Cutoff/close-only blocks new risk on every
  shard; cancels/page settlement proceed locally.
- **Settlement record and price:** the coordinator obtains the settlement-price quorum/evidence
  once and broadcasts `SettleExpiryBatch { contract, epoch, settlement_price, settlement_ts,
  evidence, max_positions }` to every shard with the same immutable `(contract, epoch, price,
  evidence)`. Each shard records the same `ExpirySettlement` (conflicting duplicate price rejects
  `ExpiryAlreadySettled`/`InvalidSettlementPrice`) and settles only its local positions in bounded
  pages (`settlement_cursor` local over local users). Longs receive intrinsic value from local
  clearing; shorts debit held/available, draw local insurance sub-pool, and record shortfall
  claims; release margin and close positions; all per-shard postings zero-sum. The coordinator
  tracks per-shard completion via `settlement_status:<contract>` reads and only marks the contract
  `Settled`/`Delisted` when every shard has no remaining positions for that expiry (or has
  finished its page). A range cannot migrate while a contract with the user's position is
  `Settling`/mid-page; after settlement the user's settlement records move normally.
- **Options risk/liquidation:** `options-risk` scans per-shard pages (`positions_by_contract`/
  user health derived from local accounts/positions and reference checkpoints). Account health is
  local to the user's shard because all contracts of the underlying family are co-located with
  the user. `LiquidateOptionPosition`/`AdjustOptionMargin`/`TriggerExercise` are submitted to the
  owning shard with deterministic `decision_id`/`position_seq`/`risk_epoch`; insurance draws use
  the local sub-pool, then the family coordinator waterfall/claim as in §6.5. Paid-in-full,
  cancel and reduce-only paths remain independent of stale checkpoints.
- **Exercise/settlement history:** per-user `OptionSettlement`/liquidation records move with the
  user; `ExpirySettlement` is reference data replicated/validated on every shard.

### 6.8 Global sequence and event ordering

- Each shard has its own `seq` and Raft order. There is **no global total order of user commands**
  across shards; cross-shard operations are ordered by deterministic ids, per-target router
  event order and completion records/projector.
- Within an engine target, the router is the single ordered consumer; page cursors on every shard
  are page-aligned. Same-shard fills are atomic; cross-shard fills are ordered by event key and
  applied independently.
- `min_seq`/read-your-writes apply only within a `{shard,generation,range_epoch}`. A cross-shard
  BFF operation that needs a consistent view issues per-shard barriers (e.g. transfer status
  checks source send seq then target receive seq) or reads the projector; it never assumes one
  shard's seq implies another's.
- On migration, target resequencing establishes a new local order; the router/barrier import
  preserves engine event continuity. Projector records `(family, shard, generation, seq,
  source_shard?, migration_id?)` so history can be reconstructed and audited across moves.

### 6.9 Snapshot, backup and restore

- Every shard snapshot includes its `ShardConfig` (owned ranges, role, epochs, generation),
  migration staging/metadata, product reference state, and user-scoped state. Old snapshots load
  with default single-shard config (`shard=0`, `[0,2^64)`, epoch 0).
- A **family backup** is taken at a **journal barrier (E10)**: the catalog at its epoch, one
  backup per shard recording `(shard_id, generation, catalog_epoch, state_digest, seq,
  journal_cursor, binding_watermark)`, the per-target barrier cursors, and the router control
  group journal segment covering the barrier (with barrier pages pinned until the backup
  completes). The existing checksummed `raft-backup` bundle format is reused per shard; a family
  manifest adds the catalog, shard digests/cursors and the journal segment digest.
  `backup-verify` checks each shard digest, that the catalog's range partition is complete/
  disjoint, that every target's barrier cursor matches the manifest, and that the journal segment
  verifies and contains every post-barrier page referenced by an in-flight cross-shard fill or
  transfer. A backup missing its journal segment is incomplete, never "family-consistent".
- **Restore rules:** restore a family as a unit (catalog + all shards at the same epoch + the
  covering journal segment) or, for a scratch restore that is not serving, a single shard into a
  missing/empty directory while keeping the catalog epoch ≥ backup epoch. On family restore,
  replay journal pages after each shard's recorded `seq`/cursor to a common applied watermark
  and refuse to serve (read-only/not-ready with an alert) if any shard, journal segment or cursor
  is missing or mismatched. Never restore an old shard snapshot under a newer catalog that assigns
  its range elsewhere without fencing (the shard rejects writes as soon as its restored config is
  superseded; operator must reconcile). Migration staging survives backup and resumes; an exported
  migration bundle is an external checksummed artifact and is not required for normal shard
  restore.
- Backup/restore drills repeat for multi-shard families: cross-shard fill zero-sum, transfer
  completion, insurance/clearing claims, migration mid-phase resume, a restored source never
  accepts stale-epoch writes, and missing/corrupt journal-segment restore fails closed instead of
  serving half a family.

### 6.10 Observability and audit

- **Per-shard metrics/console:** existing Raft/state/outbox/cursor/read-budget/console metrics gain
  `shard_id`, `generation`, `family_id`, owned range(s), role, `catalog_epoch`, fence/activation
  epochs, migration phase, imported sequence and logical digest.
- **Family coordinator metrics:** cross-shard posting lag/completion, target router journal lag/
  backlog/pages/cross-cell fills/unbound retries/graded close-only, journal pin age/retention,
  transfer states/receipt failures, bridge pending/backing, funding sweep shards done, expiry
  settlement shards done, risk auction/claim/insurance rebalance states, reference epoch/digest
  conflicts, migration staging/finalize state, shard decommission pending balances, catalog
  refresh/rejections. See §7.4 for the alert list.
- **BFF tier metrics (new):** per BFF shard labels `bff_shard`, `bff_generation`, plus existing
  `order_*` metrics (HTTP admission/shed, private sockets/hub/shared-poll, targets/readiness),
  catalog revision/staleness, route refreshes/retries, `WrongShard`/`StaleEpoch` retries,
  `RangeMigrating` responses, private drain/resync and history fan-out latency (§7.4). BFF metrics
  are per pod/shard and carry the BFF route stamp; ledger metrics remain the correctness source of
  truth.
- **Audit:** catalog/migration changes, admin commands, cutovers and verifications write an
  append-only audit record (migration id, actor/request id, family, range, source/target shard
  generations/epochs, barrier/import seq, logical digests, phase timestamps, blockers, outcome).
  Per-shard logs carry request id + migration id; the manager console shows family topology,
  ranges, migration progress, cross-shard incomplete completions, clearing/insurance exposures and
  guardrails. User-facing reads never expose another user's state; operator console is read-only
  plus guarded actions. BFF logs/metrics carry BFF shard/generation, catalog revision and the
  resolved ledger route stamp; user-facing reads stay scoped to the authenticated user across
  every sharded BFF replica.

---

### 6.11 Order-system BFF sharded execution: REST, private streams, caches, HPA and failure behavior

This section defines the runtime contract for the sharded-but-stateless BFF tier introduced in
§3.6. It preserves the current implementation's invariants (stateless Actix pods, ledger-only 202
intent handoff, one shared poll/watcher per target/account per pod, reconnectable streams) and
adds the multi-replica/per-shard rules. Current vs proposed is stated per bullet/table.

#### 6.11.1 REST request and order flow (spot, perp, options and Binance-compatible aliases)

1. **Edge resolution (proposed).** The authenticated gateway/edge (#40a; or an L7/Istio/Ingress
   route generator backed by the BFF catalog) extracts the authenticated `user_id` (never trusts
   an unsigned demo `userId` outside demo mode), looks up the BFF shard in its cached
   `BffCatalog` (`bffCatalogRevision`) and forwards to any ready replica of that shard's Service.
   It does not pin/stick the user to a pod or require the client to choose a shard URL; base and
   alias hosts keep working, and if the home shard has no ready endpoints the edge may route to
   any other ready BFF shard (stateless fallback). WebSocket handshakes are handled in §6.11.2.
2. **BFF route resolution.** The pod looks up the requested product's family catalog (cached
   watchable JSON; monotonic revision rejects stale reverted files) and resolves
   `user_id → RouteStamp { family_id, shard_id, generation, range_epoch, catalog_epoch }` with
   pinned-user precedence. The cache key for any per-user snapshot includes
   `(product, family_id, shard_id, generation, range_epoch, target, user, depth, catalog_epoch)`;
   catalog revision changes clear route-dependent entries. The BFF never derives a route from its
   own BFF shard range as a correctness fence.
3. **Write path (landed contract, sharded routing proposed).** For ledger-enforced targets the BFF
   builds `PlaceIntent`/`CancelIntent`/`AmendIntent` (spot), perp/options equivalents, and sends
   `Routed { stamp, command }` (or gRPC metadata + wrapper) to the owning shard leader. The ledger
   reserves and commits the intent + outbox record in one Raft entry; the BFF returns `202` with
   `intent_id` and a `status_url` as soon as the ledger confirms durability (`--order-wait-ms`
   optionally waits for the dispatcher bind). `client_order_id` deterministic keys are unchanged
   and follow the user through migration. Cancel/amend routes must carry the authenticated
   `user_id` (derived by the BFF/edge) for route resolution; order ids are shard-local.
4. **Error handling and retries.** On `WrongShard`/`StaleEpoch`/`StaleGeneration` the BFF refreshes
   the family catalog once and retries idempotently with the **same** client key; it never silently
   retries a different payload/key. `RangeMigrating`/`ShardFrozen`/target close-only map to
   retryable `503`/`423` with `Retry-After` and a typed error envelope; the client's pending intent
   remains durable if it had already committed. `TransferConflict`/idempotency conflicts are
   non-retryable. A follower returns `ForwardToLeader` as today; a shard never forwards a user
   write to another shard.
5. **Batches and multi-product requests.** Same-user, same-target batches use the ledger's
   existing `SubmitBatch` limits (`MAX_BATCH_COMMANDS=128`, `MAX_BATCH_WEIGHT=256`,
   `DEFAULT_ENTRIES_PER_WRITE=8`); route stamping is per sub-command and validated inside batches,
   including weight accounting for routed/postings payloads. Requests touching multiple users or
   product families group by owning route and return per-item results; there is no cross-shard
   atomic transaction. Wallet/transfer creation resolves source/destination family routes and
   records durable ledger transfer ids; BFF retry after a lost response is idempotent by those
   deterministic ids.
6. **Inline mode.** `--order-entry inline` (BFF writes the engine directly) is rejected for
   sharded targets; ledger-only 202 handoff is mandatory so the ledger state machine is the single
   write fence and pending intents survive BFF pod loss/scale-down. Legacy non-ledger demo targets
   keep their existing inline path only in single-shard, non-ledger deployments.

#### 6.11.2 Private WebSocket flows under stateless sharding and HPA

Surfaces (unchanged): `/api/v1/private/stream`, `/api/v1/private/events`,
`/api/v1/private/assets`, `/private/stream`, `/ws/<listenKey>`, options native
`/options/v1/private/*` and `/eapi/v1/private` user-data stream; listen keys are created/kept
alive/deleted on `/api/v3/userDataStream`, `/fapi/v1/listenKey`, `/eapi/v1/listenKey` and
`/options/v1/private/listen-key`, sharing one store.

- **Connection admission and routing.** Edge/load balancer may send a WebSocket upgrade to any
  ready BFF replica (home shard preferred; stateless fallback allowed). Because a listen key (or
  signed user token) identifies the user in the shared store, any pod can validate it and resolve
  the user's ledger route(s); no stuck session ownership is required. The existing same-origin
  check, `PrivateSocketLimiter` (per-replica 8,192 total/16 per user; 429 per-user/503 global,
  1013 slow-consumer close) and per-pod admission (`--max-inflight-requests`) remain as per-pod
  ceilings; aggregate per-user caps under HPA/sharding move to edge/shared accounting (O20).
- **Snapshot and incremental frames (current behavior preserved).** On connect the desk stream
  sends a `SNAPSHOT` (with assets) and streams normalized Binance frames (`executionReport` spot;
  `ORDER_TRADE_UPDATE` + `ACCOUNT_UPDATE` perp with mark/instrument/account risk) from the
  per-target `EventHub` watcher; the options stream sends a full `SNAPSHOT` from
  `GetUserOverview` and then only changed sections (`OVERVIEW_PATCH`) with a 30 s reconciliation,
  sourced from the ledger `StreamUserEvents`/overview feed. A new pod always has empty local
  `last_overview`/replay state, so the first connection after pod change is a full snapshot; that
  is correct by construction, not a migration.
- **Reconnect and replay matrix.** Each reconnect lands on an arbitrary ready pod and must be
  self-healing:
  - **Desk (`after_log_index`/`after_ordinal`):** if the cursor is within the engine's retained
    event window, the pod backfills exact events from the engine `/events` API (owner-resolution
    as today) and streams live; if the cursor fell out of retention or is ahead/unknown, the pod
    sends a `resync` frame (reason) so the client re-reads `/api/v1/state`/restores its snapshot
    and continues from the live tail. The local 4,096-event `EventHub` ring is an optimization for
    reconnects to the same pod, not an ownership/replay guarantee.
  - **Options (`afterSeq`/`cursor`, `seq`/`fid` dedupe):** the local replay ring (512 frames,
    1,024 users/pod) only serves reconnects to the same pod. On a different pod, the cursor is
    absent/out of range → emit `RESYNC` + fresh `SNAPSHOT` (existing out-of-range behavior), with
    client `seq`/`fid` dedupe preventing duplicates around the boundary. A shared NATS JetStream
    replay ring keyed by user/seq is optional if exact cross-pod cursor replay becomes a
    requirement (O19); it is a cache, never an ownership lease.
  - **Assets (`/api/v1/private/assets`):** first frame is a fresh `AssetsState` read from the
    ledger; the per-pod `AssetHub` shared poll (one per `(target,user)` per pod, 1 s→5 s adaptive
    backoff, immediate wake on local match events, concurrency cap 64) resumes on the new pod.
    Cross-pod duplicate polling is bounded by pods × distinct accounts; a shared balance-fan-out
    over NATS is an optional optimization, not correctness.
- **Listen keys and revocation.** In multi-replica/sharded mode the NATS JetStream KV backend is
  required (`--nats-url` + `--options-listen-key-bucket`, 60-minute max age); the process-local
  map is permitted only for single-replica dev/single-shard-with-one-replica. The renderer adds
  `--require-shared-listen-keys` whenever `maxReplicas() > 1`, which fails startup if NATS is
  unconfigured or the bucket cannot be opened. A configured shared backend never falls back to
  local key operations: a failed KV call returns a typed `503`/`Retry-After`
  (`listen_key_store_unavailable`) and does not mint a key. Any pod validates a key against the
  shared KV; `DELETE`/expiry publishes to `<bucket>.revoked`, which one per-process subscription
  consumes to invoke every registered hook (desk `DeskKeyRegistry` and options `OptionsWsHub`), so
  matching sockets on every pod receive `listenKeyExpired` and close. A pod that dies loses no
  key; a newly scaled pod can validate and close sockets immediately.
- **Options ledger feed and event watchers.** An options BFF pod starts its ledger feed task
  (`StreamUserEvents`/overview) lazily on the first admitted options private socket, so an idle
  replica holds no ledger stream; `EventHub` watchers start only while a target has subscribers.
  Active pods still each run one feed/watcher per target, independent of sticky sessions. For large
  replica counts, a shared NATS fan-out/relay (one upstream reader per target/family, many BFF
  subscribers) is a proposed optimization (O19); correctness never depends on exactly one pod
  owning the feed.
- **HPA scale-up, scale-down and pod loss.** Scale-up: new pods become ready, the Service/edge
  distributes new REST calls and upgrades to them; no rebalance of existing sockets is required.
  Scale-down/rollout/pod kill: SIGTERM flips `/ready` to `503` `{"ready":false,"draining":true}`
  (liveness stays `200`), rejects new non-probe requests with retryable `503`/`Retry-After`
  (`kind: "draining"`), completes in-flight REST requests, sends a reconnectable close
  (`1012`/`"server draining; reconnect"`; `listenKeyExpired` only when revoked) to private
  sockets, and exits within `terminationGracePeriodSeconds: 30` (5 s `preStop` + up to 15 s Actix
  drain + margin). Clients reconnect with jittered exponential backoff to the edge, land on any
  ready pod and resync/snapshot. Pending intents and outbox/leases are ledger-side; the dispatcher
  and router/ingestor are separate workers and never die with a BFF pod. Reconnect storms are
  bounded by jitter, min replicas, PDB (`maxUnavailable: 1`), HPA scale-down stabilization (300 s)
  and the per-pod limiter; operators alert on
  `order_private_socket_drain_total`/reconnect spikes and `order_http_rejected_draining_total`.
- **Drain and migration signals to clients.** On a catalog revision change that moves a user's
  ledger route, a pod may send a `resync`/route-changed frame (or close 1012) so the client
  refreshes `/api/v1/state`, exchangeInfo and starts a fresh stream snapshot; writes in flight
  during `RangeMigrating` get retryable 503/423. No client is ever told to connect to a specific
  shard host.

#### 6.11.3 Cache, watcher, listen-key, replay and limiter semantics (current → sharded rule)

| State (currently per pod unless noted) | Current implementation | Sharded/stateless HPA rule and failure behavior |
|---|---|---|
| Desk state cache | `(depth, user_id)` snapshot, 1 s TTL, bounded 256 views; invalidated by local writes; gated by engine `events_status` cursor. | Ephemeral; key includes product/family route tuple + catalog epoch. Clear on catalog reload/route change and local writes. Never authority; stale entry behind a cutover is not served because route-key check misses and ledger read carries `min_seq`/route stamp. Pod loss just causes a read-through. |
| Full-book cache / perp user-state cache / `trade_fills` cache | 1 s per-target full book; per-user perp state; incremental fill cache for history. | Per-pod read-through caches for engine/ledger data; rebuild on new pod; no cross-pod invalidation required for correctness because writes are ledger-ordered and reads use route-scoped barriers. History pages are not served from a stale cross-route cache. |
| Target phase/close-only cache | 500 ms TTL, 750 ms probe timeout, background coalesced overlay of ledger `GetTargetStatus`; options contract phase from catalog. | Per-pod; ledger gate is authority (and router broadcasts graded close-only across shards); a stale overlay may briefly mislabel UI but the ledger rejects unsafe writes. Cap probes per pod; no BFF ownership. |
| `EventHub` watcher/ring | One engine event watcher per target per pod, 4,096-event local ring, on-demand subscribers. | Ephemeral; reconnect on another pod uses engine retained window backfill or resync. Watcher count scales with active pods; shared NATS relay optional (O19) to reduce N× engine long-polls. |
| `AssetHub` shared poller | One shared poll per `(target,user)` per pod, 1 s→5 s adaptive backoff, wake on match event, concurrency 64. | Ephemeral; new pod sends fresh snapshot and resumes polling. Multiple pods may poll the same account (bounded by pods × accounts); optional shared fan-out later. Not an ownership lease. |
| `OptionsPrivateState.last_overview` / `OptionsWsHub` | Per-pod last-sent overview map, local socket hub, per-pod ledger feed task started lazily on the first admitted options socket. | Ephemeral; any pod can serve any user and rebuilds full `SNAPSHOT` then diffs; active pods each run a feed (shared NATS relay optional, O19), idle pods hold none. |
| Options replay ring | Process-local per-user ring: 512 frames, 1,024 users; out-of-range → `RESYNC`+`SNAPSHOT`. | Same-pod reconnect optimization only. Cross-pod reconnect emits `RESYNC`+fresh `SNAPSHOT` or uses an optional shared JetStream replay cache (O19). Never a per-user ownership lease. |
| Desk cursor backfill | `EventHub` local ring + engine retained event window/`/events` long-poll. | Engine retained window is shared across pods; exact cursor backfill works on any pod within retention; otherwise `resync` + state refresh. |
| `ListenKeyStore` | Process-local map only when no shared backend is configured (single-replica/dev); NATS JetStream KV when `--nats-url` is set (max age 60 min, one `<bucket>.revoked` subscription fans out to desk and options hooks). Configured backend fails closed with typed `503 listen_key_store_unavailable`; `--require-shared-listen-keys` fails startup if NATS is missing/unreachable. | Shared NATS KV is **required** for multi-replica and sharded BFF mode (validated when `maxReplicas() > 1`); every pod validates keys/revocations and closes local sockets. Process-local only for single-replica dev. |
| `PrivateSocketLimiter` | Per-replica 8,192 total ceiling; aggregate per-user cap (default 16) enforced across replicas with a shared NATS JetStream KV entry `<bucket>-sockets` (per-pod count lease, 30 s TTL renewed every 10 s, released on disconnect; stale leases pruned on CAS). 429/503; 1013 slow consumer; SIGTERM drain closes sockets with 1012. Degraded shared store keeps the per-replica per-user cap and increments `order_private_socket_shared_cap_degraded_total`. | Per-pod global ceiling remains as a safety valve; per-user cap is aggregate in multi-replica mode. Shared-store degradation is surfaced by `order_private_socket_shared_cap_backend{backend="nats"|"local"}` and the degraded counter; per-replica approximation only while degraded. Drain closes sockets with 1012, not 1013. |
| Per-identity REST rate limiter | With `--nats-url`, fixed-window counters live in shared NATS JetStream KV `<bucket>-ratelimit` (120 s max age, CAS updates, hashed identity keys) so one user's combined traffic across every replica hits one limit and headers agree; without NATS it is process-local. Defaults 2,400 weight/min, 300 orders/10s, 1,200 orders/min; 429/418. Degraded shared store falls back to local safety cap and increments `order_rate_limit_degraded_total`. | Multi-replica systems require NATS, so limit enforcement is aggregate; degraded/local mode is clearly exposed by `order_rate_limit_backend{backend="nats"|"local"}` and never fails open. Per-pod shed (`--max-inflight-requests`) remains. |
| `leverages` demo map | Per-pod map keyed by engine sequence for demo freezes. | Display metadata only (desk leverage tag and freeze estimate); no ledger-mode risk/margin/reservation path reads it. With HPA a cancel/amend on another pod loses only the demo estimate; real leverage/risk is ledger-side. |
| `min_applied` engine barrier | Per-pod atomic highest write log index; follower reads wait on it. | Engine index barrier is target-scoped and valid from any pod; client ledger read barrier is route-stamped `min_seq` forwarded per request. After migration, old source seq is dropped, never sent to target. |
| Pending intent / outbox / leases | Ledger-side durable; dispatcher ClaimOutbox leases; BFF returns 202 + status URL. | **Not BFF state**: BFF pod loss/scale-down cannot lose or duplicate an intent; any replica/worker can complete polling/claiming via ledger. |

#### 6.11.4 Intent/status polling, dispatcher and ingestor ownership

- **Ownership remains ledger-side.** Pending intents, outbox records/leases, bindings, event
  cursors, router control-group journal and completion records live in the ledger shard/control
  group. `dispatcher`/`perp-dispatcher`/`options-dispatcher` and the router/ingestor are
  standalone workers with replicated `ClaimOutbox`/router leases; they are not scheduled as BFF
  sidecars and do not depend on any BFF pod. `BFF` crash/scale-down/rollback has no effect on
  in-flight orders: the dispatcher drains the committed intent, the ingestor applies ordered
  events, and the ledger owns recovery.
- **Status lookup.** `GET /api/v1/orders/{intent_id}?target=…`, `/options/v1/orders/{id}` and the
  Binance-shaped order queries resolve the product family route from the authenticated user and
  target, then query the owning shard (refreshing the catalog if the route changed). To make this
  unambiguous in sharded mode, intent/order IDs should be globally unique or tied to the owning
  route (current spot/options IDs hash target+time+counter+client key; perp uses
  `(ms << 32) | counter` — with multiple BFF shards/pods the same timestamp+counter could collide
  across processes). Proposed hardening (O23): derive IDs deterministically from
  `(user, target, client_order_id)` where present or include a BFF-shard/pod nonce, and include
  the route stamp/owner user in `status_url`/lookup responses. The BFF may also carry the route
  metadata in a signed opaque token/URL so any replica can resolve the shard; admin lookup by ID
  requires a directory/projector read model.
- **Client retry contract.** Retrying the same `client_order_id` on any replica after a 202 is
  idempotent and returns the existing intent; clients must never mint a new key after a durable
  reserve. A retry after `RangeMigrating`/503 uses the same key and waits `Retry-After`; the
  route refresh/cutover moves the key with the user state, so the retry either finds the original
  intent on the target (if imported/committed) or applies once after activation. A cancel/amend
  rejected at fence is safe to retry after cutover because orders were drained before fence.
- **BFF health/readiness/SLO.** Per-pod `/health` (liveness) and `/ready` (readiness) stay on the
  dedicated health port; `/ready` requires targets/catalog loaded (and not draining), reports
  per-target degraded status but does not fail just because one ledger shard is unreachable (avoid
  cascading all BFF unreadiness for one shard; per-shard user requests still return typed 503).
  Catalog reload failure keeps the last good catalog (reverted revision rejected), marks a metric
  and alerts; a pod that never loaded a catalog is not ready. On SIGTERM a pod flips readiness
  false, stops accepting, drains sockets/requests and exits. `OrderSystem.status.shards[]` reports
  per-shard Deployment replicas/ready (observed per Deployment in sharded mode). Planning SLOs:
  catalog publish→edge/BFF reload p99 ≤ 5 s; route lookup cache hit overhead ≤ 1 ms; private
  reconnect/resync p99 ≤ 2–3 s on a healthy pod; SIGTERM drain within `terminationGracePeriod`
  (30 s rendered: 5 s preStop + up to 15 s server drain; tune with HPA/PDB); zero lost/duplicated
  intents; BFF shard HPA scale-up ready
  within the normal Kubernetes pod startup budget; see §8.3.

---

### 6.12 Order, trade, exercise and wallet history aggregation across shards

**Current surfaces and sources (landed):** spot `/api/v3/allOrders`, `/api/v3/myTrades`;
perp `/fapi/v1/allOrders`, `/fapi/v1/userTrades`, `/fapi/v1/income`, `/fapi/v1/positionRisk`;
options `/options/v1/orders`, `/options/v1/overview`, `/eapi/v1/historyOrders`,
`/eapi/v1/userTrades`, `/eapi/v1/exerciseRecord`, `/eapi/v1/bill`; wallet `/api/v1/assets`,
`/api/v1/state`, `/api/v1/wallet/transfers`; private streams/replays above. Today these read the
target ledger's retained intents/orders/fills/settlements/transfers for the user, the retained
engine event window/`trade_fills` cache for fills/income, the options ledger overview/fill/
settlement records, and merge perp+options transfer histories for the wallet. They assume one
ledger address per target; there is no route stamp or cross-shard fan-out.

**Sharded aggregation rules (proposed):**

1. **Single user, single family → one owning shard.** Resolve `(family, user) → RouteStamp` and
   read the user's current shard only. User-scoped order/fill/settlement/transfer/dedupe/history
   rows move with the user during migration (retained terminal rows frozen/archived on the source
   after cutover), so post-cutover reads never query the old shard. The response carries the route
   stamp and the shard's read barrier (`min_seq`/`as_of_seq`). Engine-window-derived fills resolve
   entries through the owning shard's retained bindings; public book/trade/klines/bars
   (`/api/v3/depth|trades|aggTrades|klines`, `/fapi/v1/*` market reads, options `depth/trades`)
   stay engine/market-data sourced and are unaffected by ledger sharding.
2. **Cross-product / multi-underlying user reads → bounded fan-out + deterministic merge.** A
   user may be on different shards per product family (spot, perp, each options underlying).
   `/api/v1/assets`, `/api/v1/state` wallet sections, `/api/v1/wallet/transfers`,
   `/options/v1/overview` across multiple underlyings, and any combined history endpoint fan out
   one read per owning `(family,user)` route with bounded concurrency/timeout (reuse the options
   phase-probe pattern: bounded concurrency, shared lazy clients per ledger address, per-shard
   timeout). Each section/row carries its route stamp and barrier; merge uses a deterministic total
   order on stable fields — e.g. `(timestamp_ms, family_id, shard_id, record_id/trade_id, seq)` —
   with explicit tie-breakers and dedupe by `(family_id, shard_id, record_id)`. Never compare a
   raw `seq` from two shards or assume the merged view is a cross-shard snapshot. Default failure
   policy: required-product fan-out failure returns a typed retryable `503` with `Retry-After`
   (and per-section error details in `data`); an optional partial mode may return available
   sections with `X-Partial: true` only where clients can tolerate gaps (O21).
3. **Route-stamped history cursors.** Every cursor (`X-Next-Cursor`/`X-Has-More`,
   `X-Options-Next-Before`, `before`/`cursor`/`fromId`) becomes opaque and includes
   `{family, shard_id, generation, range_epoch, keyset/seq, catalog_epoch}` (and section merge
   metadata for combined reads). On each page the BFF validates the cursor route against its
   current catalog; if the user's range migrated (route tuple changed) or the cursor is from a
   source generation, return `409`/typed `stale_cursor` (or `resync_required`) with the current
   route stamp so the client restarts from the first page; never replay a source `seq` on the
   target or merge rows across epochs. Imported retained history preserves stable record/trade/
   order IDs and timestamps for display/audit, but shard-local sequence fields are resequenced
   with the source seq retained in audit metadata; clients must treat sequence fields as
   route-scoped. `min_seq` read-your-writes from a previous write applies only to that family's
   route tuple; other sections are read at their own current barrier (documented per section).
4. **Intent/order/trade lookup by ID.** Status/order routes include or derive the authenticated
   user and product family so the BFF can resolve the owning shard (any replica, §6.11.4). An
   order/trade ID alone is not a cross-shard key; operator/global lookup uses the projection/
   directory (read model; may lag) or scans shards via the catalog with bounded fan-out. Trade
   history rows resolve maker/taker ownership through the owning shards' binding logs/receipts
   where needed.
5. **Global/operator/admin history.** Operator console/reporting queries fan out across all family
   shards (or read the asynchronous projector/PostgreSQL read model), page each shard with its
   own cursor, merge-sort deterministically and show per-shard lag/barrier; they are read-only and
   never assume a global seq. The projector is also the reconciliation view for cross-shard
   clearing/insurance and incomplete completions (R2), and may lag.
6. **Caching and correctness.** Per-pod caches never serve a history page across a route/catalog
   epoch change; cache entries are keyed by full route tuple + cursor/catalog epoch and dropped on
   catalog reload. A merged response is eventually consistent per section by design; the UI shows
   per-section freshness/route revision if needed. Public market data and engine history retention
   continue to serve all users regardless of ledger shard ownership.
7. **Migration/failure interaction.** During drain, reads can be served from the source at barrier
   seq; during fence→activation the source is read-only and the catalog still points there, so
   reads continue; after activation/catalog publish route resolution moves to the target and old
   cursors get `stale_cursor`/resync. If a shard is unreachable, single-family reads fail with a
   retryable typed error; multi-section reads follow the failure policy above. Private streams
   mirror the same rule (§6.11.2). BFF shard change itself does not affect history cursors because
   cursors are ledger-route-scoped, not BFF-pod-scoped.

---

## 7. Wire/API/snapshot/command evolution and rollout

### 7.1 Versions and compatibility

Current product release trains (code at design time): spot wire **v6** / snapshot **v8**; perp
wire **v8** / snapshot **v9**; options wire **v3** / snapshot **v5**. Each ledger bumps its own
wire and snapshot version when sharding fields/commands land (planning targets: spot wire v7 /
snapshot v9; perp wire v9 / snapshot v10; options wire v4 / snapshot v6; final numbers follow the
implementation). Rules:

- **No mixed-version voters** within a ledger family. A wire/snapshot bump requires stopping the
  family or upgrading all voters together; `LedgerService`/`PerpLedgerService`/
  `OptionLedgerService` release gates reject a mixed rollout. A single shard family is upgraded
  at once; multiple shards of a family must all be on the sharding-capable release before the
  feature gate is enabled/any range migration starts.
- **Appended commands/error codes.** New command/error variants are appended at the end of each
  product's enum so existing postcard variant indices stay stable. `Routed { stamp, command }` is
  an appended wrapper; old commands remain accepted in single-shard mode (a server synthesizes a
  route from the default shard) and new clients must not send new variants to old voters. **Any
  existing command whose fields change is not mutated in place:** e.g. the current `SetBridgeBacking`
  is replaced by an appended `SetBridgeBackingObservation` variant carrying observation
  epoch/time/liability, while the old variant remains accepted in single-shard compatibility mode
  (or the field change is explicitly listed as a stop-the-family breaking change). The same rule
  applies to any receipt/post/posting/journal command; the debate's code audit (R1-R12) found the
  earlier draft's `SetBridgeBacking` mutation contradicted the append-only claim.
- **Breaking-change list and downtime:** every product bumps its wire and snapshot version; all
  voters of every shard in a family must be stopped together or upgraded together (no mixed-version
  voters, no one-voter-at-a-time roll across incompatible releases). Downgrade is impossible after
  the first upgraded write, and certainly after a split/range migration; record the exact breaking
  changes (new snapshot fields, `AccountOwner::Clearing`/spot canonical-hash change, user-scoped
  dedupe schema/replacement of unbounded spot `seen_fills`, new commands/errors/read keys) in each
  product release note. Workers/BFF move to the new wire after voters; old workers sending
  existing commands remain valid only in single-shard compatibility mode.
- **Feature gate:** `--sharding-enabled` / `--shard-id`, `--shard-generation`, `--family-id`,
  `--catalog-file`/`--catalog-url`, and `--user-range` (repeatable) on ledger nodes; config in
  the cell CRs. With sharding disabled (`shard_id=0`, `[0,2^64)`, epoch 0) behavior and performance
  remain the current single-cell path. BFF sharded mode is a separate `OrderSystem` feature gate
  (`bffCatalogFile`/sharded rendering) defaulting off: with it off, the current one stateless
  Deployment/Service/PDB/HPA serves every user and BFF shard is the single `[0,2^64)` shard.
- **BFF/edge rollout and rollback:** because the BFF is stateless, a new BFF release rolls with
  `maxUnavailable: 0`/`maxSurge: 1` and HPA/PDB without data migration. Order: (1) resolve the
  debate P0 fixes before M2; (2) upgrade/stop ledger voters for the new wire; (3) deploy the
  catalog-aware BFF release in single-shard mode (still one Deployment/HPA) and require shared
  NATS JetStream listen-key KV before running more than one replica; (4) enable BFF sharding:
  render one Deployment/Service/PDB/HPA per BFF shard, publish the BFF catalog and switch the edge
  route (warm new shard to Ready first; canary/one range; old base/alias Ingresses stay as
  fallback); (5) enable ledger sharded mode and migrate ranges. Rollback of BFF shard routing/edge
  is safe at any point (no BFF state; pending intents ledger-side; private clients reconnect and
  resync). Rolling the BFF image back is safe only to a release compatible with the current ledger
  wire; after ledger voters are upgraded, old wire commands are not guaranteed. The BFF route
  stamp `BffRouteStamp` is versioned for cache/log compatibility, not a ledger fence.
- **Workers/BFF rollout (ledger side):** upgrade all voters (group stopped or all-at-once) before
  enabling new commands; then roll workers/BFF/CLI; old workers sending existing commands continue
  to work against new voters in single-shard mode. New worker behavior (catalog routing, broadcast
  reference, cross-shard posting/coordination, router journal) requires the new release.
  Options/perp/spot upgrade independently because their wire/snapshot families are independent;
  cross-product bridge coordinator needs both endpoints upgraded before enabling sharded mode on
  either side. `--order-entry inline` is rejected in sharded mode and must be migrated to
  ledger-only before a target's sharding gate is enabled; the standalone dispatcher/ingestor/router
  workers remain ledger-owned and are not co-scheduled with BFF pods.

### 7.2 New commands, read keys and admin surface

All commands are replicated through the product's existing Raft/API envelope; names below are
proposed and should be appended per product (common shape shown once; per-product payload carries
its typed rows).

| Area | New command / read key (per ledger where applicable) |
|---|---|
| Shard/catalog config | `SetShardConfig { family_id, shard_id, generation, ranges, catalog_epoch, role, fence_epochs }`; read `shard_status`, `shard_ranges`, `range_owner:<user>`, `catalog_epoch` (admin/status). `Routed { stamp, command }` wrapper. |
| Migration admin | `BeginMigration { migration_id, kind, range, source_shard, source_generation, target_shard, target_generation, target_epoch, drain_policy }`; `SetRangeState { range, state, epoch, migration_id }`; `FreezeRange { migration_id, range, epoch }`; `PinJournal { migration_id, from_cursor }`; `UnfreezeRange { migration_id, range, epoch }`; `ImportMigrationChunk { migration_id, chunk_index, chunk_count, payload, crc32 }`; `ApplyMigrationImportBatch { migration_id, chunk_index, rows, ... }`; `FinalizeMigrationImport { migration_id, range, source_shard, source_generation, fence_epoch, expected_logical_digest, barrier_cursors, target_start_seq }`; `ActivateRange { migration_id, range, epoch }`; `ReleaseRange { migration_id, range, epoch }`; `AbortMigration { migration_id, range, epoch }`; `DropMigrationImport { migration_id }`; `DecommissionShard { shard_id, generation, expected_seq, expected_digest, balances }`. Reads: `migration_status:<id>`, `migration_staging:<id>`, `export_manifest:<id>`, `shard_decommission_status:<shard>`. |
| Reference sync | `SyncReferenceState` / product-specific `ApplyReferenceSnapshot` carrying instruments/contracts/policies/risk/mark checkpoints/funding state/contract statuses/expiry settlement records + monotonic `reference_epoch` + canonical payload `digest`; read `reference_state`/`reference_digest`; rejects lower epoch (`StaleReference`) and same-epoch/different-digest (`ReferenceConflict`). Spot may only need asset/target metadata. |
| Routing/bindings | Extend perp `BindPerpOrder` with an appended `BindPerpOrderRouted { ..., cell, generation, range_epoch }` (keep existing variant); add spot `BindOrderRouted`/options `BindOptionOrderRouted` and a `bindings_page:<after>:<limit>` read analog, or a common binding record per ledger. Add `BindingsUpdated`/binding watermark if not present. |
| Cross-shard fills | Perp already has `ApplyPerpPostings { target, engine_id, cursor, postings }`. Add spot `ApplySpotPostings` and options `ApplyOptionPostings` with the same `(event_id, kind, sequence, counterparty, side, price, volume, notional, fee, fee_asset/role)` semantics and page cursor. Add completion/read keys `fill_completion:<target>:<log_index>:<ordinal>` (projector/coordinator), `posting` reads for missing side diagnostics. |
| Cross-shard transfers | `BeginCrossShardTransfer` (payload-equality idempotency), `SendCrossShardTransfer` (atomic hold→clearing + `SentReceipt`), `ReceiveCrossShardTransfer` (requires/validates verifiable source receipt against catalog generation), `CompleteCrossShardTransfer` (retains completion/tombstone), `AbortCrossShardTransfer` (rejected after `Sent` by state machine); reads `transfer:<id>`, `transfer_receipt:<id>`, `pending_transfers:<limit>`. (Same-shard `Transfer` stays.) |
| Router journal / completion | Per-family router control group commands (page append/cursor/completion/pin) and read keys `fill_completion:<target>:<log_index>:<ordinal>`, `target_ingest_cursor:<target>`, per-shard `posting_receipt:<fill_key>:<role>`, `posting_lag`, `posting_cursor`, `journal_pin:<migration_id>`, `journal_retention`; router journal retention/backlog metrics; per-shard `AdvanceCursor` batch for lag. |
| Risk/insurance/funding | `DebitInsurance`/`CreditInsurance` paired pool transfers with source send receipts; `PrepareAdlOrder`/`ActivateLiquidation` (or product-specific auction prepare/activate), `ApplyRiskClawback { decision_id, user, kind, max_amount }`, `RecordShortfall` (to internal `BadDebt(family)`/claim, never a user bucket; appended owner/account variant, negative internal balance allowed); per-shard funding commands already exist and are broadcast (`BeginFundingSweep`/`SettleFundingChunk`/`EndFundingSweep`); per-shard options `SettleExpiryBatch` already exists and is broadcast with identical price/epoch; bridge backing observation uses an **appended variant** (e.g. `SetBridgeBackingObservation { asset, spot_escrow, liability, backed, observation_epoch, observed_at_ms }`) rather than mutating existing `SetBridgeBacking` fields; `BridgeLiabilityGlobal` read/coordinator. |
| Errors | Append `WrongShard`, `StaleEpoch`, `RangeMigrating`, `ShardFrozen`, `MigrationConflict`, `UnknownMigration`, `ImportPending`, `StaleBacking`, `StaleReference`, `ReferenceConflict`, `FencedRangePosting` (as applicable per product; reuse existing `TransferConflict`, `TargetClosed`, etc.). |
| Snapshot fields | `ShardConfig { family_id, shard_id, generation, owned_ranges, role, catalog_epoch, fence_epochs }`; `MigrationStaging`/`MigrationShadow`/`MigrationMeta`; `RangeState`; `TransferCompletion`/`SentReceipt`/`PostingReceipt`/`FillCompletion` records; `ReferenceState { reference_epoch, digest, payload }` and `reference_digest`; per-user bounded dedupe indexes/keys (`seen_external (user,kind,ref)`; `seen_fills (user,role/order,event_id)` ring/watermark anchored to target cursor — replaces spot's unbounded global map); `BadDebt(family)` internal account/claim rows (appended `AccountOwner`/`AccountKey` variant); router bindings for spot/options; per-target `barrier_cursors`/binding watermarks. Canonical state hash includes all deterministic fields except transient derived indexes/staging (staging included while present or explicitly excluded with deterministic rules). Router control group has its own small snapshot (journal/cursors/completions/pins) in its family release. |

**Route stamp wire shape:** new `RouteStamp` fields are fixed-width (`family_id: u64`, `shard_id:
u32`, `generation: u64`, `range_epoch: u64`, optional `catalog_epoch: u64`) and are carried in the
`Routed` wrapper (or gRPC request metadata plus wrapper) so the **replicated state machine**
validates ownership/epoch. The BFF and workers must always send the stamp in sharded mode;
server-generated/worker broadcast commands carry the target shard's current epoch.

### 7.3 Control plane, operator API and runbook

- **Catalog CR:** add a `LedgerFamily` object (or equivalent manager-owned catalog) per product
  family with `product`, `family`, `catalogEpoch`, `shards[]`, `ranges[]`, `pinnedUsers[]`,
  `migrations[]`, `release` constraints, plus a router-control-group reference/state. Each shard
  remains a `LedgerService` / `PerpLedgerService` / `OptionLedgerService` cell (existing
  StatefulSet/PDB/NetworkPolicy/worker rendering) labeled with `matching.io/family` and
  `matching.io/shard`; the renderer seeds `shard_id/generation/ranges/family_id/sharding-enabled`
  args and bootstrap reference files. The manager exposes `GET/POST /api/v1/ledger-families` (or
  product-prefixed routes), detail, catalog, plan, migration create/status/abort/reverse, and a
  GUI topology/migration view.
- **OrderSystem BFF shards (proposed):** extend `OrderSystem.spec` with a `bffShards[]` catalog
  (`name`, `generation`, half-open `ranges[]`, per-shard autoscaling/min/max/CPU-normalized HPA
  policy, optional ingress host/edge route, release/image) and a watchable BFF catalog
  revision (control-plane CRD/manager API authoritative; a ConfigMap/JSON mirror only where
  digest/revision-verified or small/dev); in sharded mode the renderer emits one
  Deployment/Service/PDB/HPA per BFF
  shard plus the edge/gateway route (or updates the existing edge CR/config) and base/alias
  Ingresses; `OrderSystem.status.shards[]` reports per-BFF-shard replicas/ready/catalog
  revision/range. The edge/gateway consumes the BFF catalog (and its own auth contract, #40a);
  BFF pods mount their shard range/name and all family catalogs, verify catalog revisions
  monotonically, and reject reverted files. Renderer validates no overlapping ranges, complete
  coverage of non-pinned users, pinned-user exclusions, unique shard names, release compatibility
  with family wire releases, and refuses sharded mode on targets still using inline order entry.
  BFF readiness/liveness use the existing dedicated health port; PDB/rolling policy and
  `terminationGracePeriodSeconds` are rendered per shard.
- **Operator CLI:** extend `ledger-cli`, `perp-cli`, `options-cli` (or add a shared
  `ledger-shardctl` binary) with:
  ```text
  <cli> shard catalog --family perp:default
  <cli> shard plan --family perp:default --kind split --from 250000 --to 500000 --target-shard 1
  <cli> shard migrate create --file migration.json
  <cli> shard migrate status <migration-id>
  <cli> shard migrate abort <migration-id>        # allowed only before activation
  <cli> shard migrate resume <migration-id>
  <cli> shard migrate reverse --file reverse.json # after activation
  <cli> shard verify --family ... --migration-id ...
  <cli> shard export --family ... --range 250000:500000 --out bundle.mrs
  ```
  Example migration plan:
  ```json
  {
    "migrationId": "mig-2026-12-17-0001",
    "family": "perp:default",
    "kind": "split",
    "range": {"fromUser": 250000, "toUser": 500000},
    "sourceShard": 0,
    "targetShard": 1,
    "catalogEpoch": 42,
    "newRangeEpoch": 18,
    "drainPolicy": "cancel",
    "drainTimeoutMs": 300000,
    "target": {"create": false, "capacityPrecheck": true},
    "retentionDays": 7
  }
  ```
- **Runbook (operator):**
  1. Preflight: `shard plan` confirms capacity, release compatibility, no overlapping migration,
     and blocker counts (`drain_preview` read, including prepared ADL/backstop/liquidation orders).
     Announce/confirm maintenance impact for open orders in the range; apply planner
     hysteresis/cooldown and user-visible migration notice policy. Confirm BFF sharded mode is
     ledger-only (no inline targets), shared NATS listen-key KV is enabled for multi-replica BFFs,
     and the edge/BFF catalog watch is healthy.
  2. Prepare target: ensure shard StatefulSet is Ready with 3/5 voters and reference digest
     matches; controller creates migration record (`Preparing`); optional BFF shard warm-up (new
     stateless Deployment ready) can run in parallel with no data copy.
  3. Start migration: `migrate create` enters `Draining`; watch blocker gauges/decreasing orders;
     resolve quarantines/operator issues; verify BFF maps `RangeMigrating` to retryable 503/423
     with `Retry-After` and pending intents are not lost; wait for `Fenced`/`Importing`/`Verified`.
  4. Cutover: controller activates target and publishes family catalog; edge/BFF catalog reload
     confirmation (catalog revision increased, route-dependent caches cleared), private streams
     resync or close 1012/reconnect, `RangeMigrating` rate drops to zero; verify target
     serving/read-your-writes and cross-shard fills/clearing zero-sum; verify history cursors from
     before cutover return `stale_cursor`/resync rather than mixing epochs.
  5. Cleanup: after retention and projector reconciliation, run/confirm `ReleaseRange` and retired
     shard deletion; verify backups include the new family catalog; old BFF shard pods (if a BFF
     range was reassigned) can be drained/scaled down independently with no data export.
  6. Rollback: if abort before activation, `migrate abort` unfreezes source and drops staging; if
     a defect appears after activation/writes, plan a reverse migration (new migration id, roles
     reversed) rather than flipping the catalog. BFF shard/edge routing can be rolled back at any
     time because BFF state is ephemeral and pending intents/outbox are ledger-side; never roll a
     ledger catalog back to a divergent source and never roll BFF image to an incompatible wire
     release.
- **Shard rebalancing** is a plan/preview plus explicit/automated apply with one migration at a
  time per target; automation requires the same gates and can be paused globally.

### 7.4 Metrics and alerts

Per-shard labels: `family`, `product`, `shard_id`, `generation`. The table includes the
second-review metrics for catalog/reference, pin/staging, decommission and BFF fallback/drain
(E11).

| Metric | Purpose |
|---|---|
| `ledger_catalog_epoch{family}`, `ledger_shard_info{family,shard,generation,ranges,role}`, `ledger_catalog_stale_clients_total` | Topology/refresh health |
| `ledger_wrong_shard_requests_total`, `ledger_stale_epoch_rejections_total`, `ledger_range_migrating_rejections_total` | Client/router staleness and freeze impact |
| `ledger_migration_phase{family,migration_id,phase}`, `ledger_migration_age_seconds`, `ledger_migration_freeze_seconds`, `ledger_migration_drain_blockers{kind}`, `ledger_migration_rows_total`, `ledger_migration_bytes_total`, `ledger_migration_import_chunks_total`, `ledger_migration_digest_mismatch_total` | Migration progress/health |
| `ledger_range_owned_users{family,shard}`, `ledger_range_rows{...}`, `ledger_shard_snapshot_bytes`, `ledger_read_budget_*` | Capacity/envelope |
| `ledger_cross_shard_fill_postings_total`, `ledger_cross_shard_fill_incomplete`, `ledger_cross_shard_posting_lag_seconds`, `ledger_clearing_imbalance{asset}` | Cross-shard fill correctness/latency |
| `ledger_transfer_pending`, `ledger_transfer_stuck_seconds`, `ledger_bridge_pending/failed/stuck`, `ledger_bridge_backing_age_ms` | Transfers/bridge |
| `ledger_insurance_pool_balance{shard,pool,asset}`, `ledger_risk_claim_pending`, `ledger_risk_claim_age_seconds`, `ledger_adl_prepared_orders`, `ledger_funding_sweep_shards_done`, `ledger_expiry_settlement_shards_done` | Shared pools, funding, expiry, liquidation |
| `ledger_target_close_only{shard,target}`, `ledger_router_unbound_retries`, `ledger_router_failures` | Routing/gates |
| `ledger_router_journal_lag_seconds{family,target}`, `ledger_router_journal_backlog_pages`, `ledger_router_posting_pending{shard}`, `ledger_router_control_leader`, `ledger_posting_receipt_missing_total` | Router journal/decoupled apply/per-shard lag |
| `ledger_catalog_revision{family}`, `ledger_catalog_load_failures_total{component}`, `ledger_catalog_unavailable_components{component}`, `ledger_catalog_rejected_revisions_total{reason}`, `ledger_reference_epoch{family,shard}`, `ledger_reference_conflict_total`, `ledger_reference_stale_rejections_total`, `ledger_reference_digest_mismatch_total` | Catalog/reference convergence, fail-closed staleness and epoch/digest fencing (E1/E2) |
| `ledger_migration_staging_bytes{shard}`, `ledger_migration_shadow_batches_total`, `ledger_migration_finalize_seconds`, `ledger_migration_abort_total`, `ledger_router_journal_pin_count{family}`, `ledger_router_journal_oldest_pin_age_seconds{family,migration_id}`, `ledger_router_journal_pinned_bytes{family}`, `ledger_binding_watermark_lag_seconds{family,shard}` | Staging/shadow/finalize, journal-pin retention and binding-watermark backpressure (E3/E4/E8) |
| `ledger_shard_decommission_pending_balance{family,shard,owner,asset}`, `ledger_shard_decommission_age_seconds{family,shard}`, `ledger_bad_debt_claims{family,asset}` | Empty-shard sweep/decommission and family-wide claim sums (E6) |
| `order_bff_shard_info{bff_shard,generation,ranges}`, `order_bff_catalog_revision`, `order_bff_catalog_stale`, `order_bff_catalog_reload_seconds`, `order_bff_catalog_rejected_revisions_total` | BFF shard/catalog watch health (per pod/shard) (E2) |
| `order_bff_route_refresh_total`, `order_bff_wrong_shard_retries_total`, `order_bff_range_migrating_responses_total`, `order_bff_route_lookup_seconds`, `order_bff_spread_fallback_total`, `order_bff_hpa_desired_replicas{bff_shard}`, `order_bff_drain_over_grace_total` | Route staleness/failover, stateless spread fallback, HPA and drain (E7/E9) |
| `order_private_socket_active{bff_shard}`, `order_private_socket_drain_total`, `order_private_socket_reconnect_resync_total`, `order_private_socket_rejected_total`, `order_bff_history_fanout_seconds` | Private-stream HPA/drain/resync and cross-shard history latency |

Alerts: `LedgerMigrationStalledOrExceededFreezeBudget`, `LedgerMigrationDigestMismatch`,
`LedgerWrongShardSpike`, `LedgerMissingCrossShardPosting`/`LedgerClearingImbalance`,
`LedgerTransferStuck`, `LedgerBridgeUnderBacked`/`BridgeBackingStale`, `LedgerRiskClaimStuck`,
`LedgerFundingSweepIncomplete`, `LedgerExpirySettlementIncomplete`,
`LedgerShardSnapshotNearCap`, `LedgerCatalogRevisionRevert`,
`LedgerCatalogRejectedRevision`, `LedgerCatalogUnavailableStale`,
`LedgerReferenceConflict`, `LedgerReferenceDigestDivergence`,
`LedgerRouterJournalBacklog`, `LedgerRouterJournalPinNearRetention`,
`LedgerMigrationStagingNearCap`, `LedgerShardDecommissionBalanceRemaining`,
`LedgerFencedRangePosting`, `OrderBffCatalogStale`, `OrderBffRouteRejectSpike`,
`OrderBffShardUnavailable`, `OrderBffPrivateReconnectStorm`,
`OrderBffSpreadFallbackSpike`, `OrderBffDrainOverGrace`, `OrderBffHistoryFanoutSlow`.

### 7.5 Acceptance and fault-injection tests

| Level | Required coverage |
|---|---|
| Unit/property | Catalog lookup and range split/carve/merge invariants; catalog validation/JSON u64 decimal-string schema round-trip for every ID/seq/epoch/amount/cursor; route stamp epoch/generation validation; shard config transitions; bundle canonicalization/digest/resequencing; import staging/shadow-batch idempotency/conflict and `FinalizeMigrationImport` single visibility point; per-product invariant checks; user-scoped dedupe keys; broadcast reference next-epoch/identical-retry/lower-epoch/conflicting-digest matrix; `BadDebt` negative-internal/never-user invariant. |
| Spot multi-shard | Two/three-shard lab: same-shard and cross-shard fills; `ApplySpotPostings` duplicate/retry; router leader kill; missing posting close-only broadcast + operator reopen; user transfer same/cross shard; bridge with user spot shard + pinned escrow; snapshot/restore digest. |
| Perp multi-shard | Existing D21 two-cell/router tests extended to catalog routes/generations; cross-shard fills/clearing; funding sweep across shards with mismatch/catch-up and capped payer shortfall; liquidation/ADL local + coordinated cross-shard prepare/activate, fallback waterfall, clawback/insurance claims; bridge/backstop pinned user; conditionals/risk gates; migration with open positions/conditionals/cancelled orders/quarantines. |
| Options multi-shard | New router/`ApplyOptionPostings` cross-shard fills; margin/risk checkpoint broadcast and stale rejection; expiry settlement paged across shards with identical price record and shortfall/insurance; liquidation/risk close; fill/settlement history; migration with positions in `Settling` blocked then completed; bridge. |
| Migration fault injection | Kill/restart controller, source leader, target leader, and client at each phase; crash before/after fence, between chunks, during shadow-apply batches, before/after `FinalizeMigrationImport`, after activation before catalog publish, during cleanup; network partition source/target/controller; duplicate admin/import/finalize commands; catalog replicate/revert/CAS failure keeps `CutoverPending` and never rolls back; catalog watch outage/stale lease fail-closed; abort before activation never reuses `E+1` (`UnfreezeRange E+2`), retry epoch exceeds every observed epoch; stale stamps from the aborted attempt rejected; split/merge/carve single user; target capacity/reference mismatch; journal pin prevents prune and activation gate raises `FencedRangePosting` on a barrier→activation posting; staging byte cap rejection. |
| Cross-shard ops | User transfer crash/retry/duplicate; missing/forged/stale-generation source receipt and signed-receipt key rotation rejection (R1/E9); transfer `Received` then user migration then `Complete` binds current owner/record chain (E13); bridge crash between every leg and across a user spot migration; insurance rebalance paired transfer with receipt proof and shard decommission sweep (E6); funding/expiry partial shard failure and resume; projector zero-sum/fill-completion/claim reconstruction; router journal replay/retention/backpressure, pin release only after cleanup, binding prune only below min watermark (E3); `PostingReceipt` stays on applying shard through user migration/`ReleaseRange` while referenced (E14); backup/restore family at every migration phase including journal-barrier manifest and missing-segment restore refusal (E10). |
| BFF sharding & stateless HPA | Two+ BFF shards with overlapping target/ledger routes: edge/catalog `user_id` routing, any replica serves any user, cross-shard stateless fallback, spread mode with no authenticated edge, no sticky session; HPA scale-up/scale-down/pod kill/rolling update while REST calls and private WebSocket streams are active — reconnect to another pod yields `SNAPSHOT`/cursor backfill or `RESYNC` without data loss; shared NATS KV listen keys/revocation across pods; process-local fallback rejected in multi-replica mode; per-pod cache route-key invalidation and stale-catalog refresh (`WrongShard`/`StaleEpoch` retry once, `RangeMigrating` 503/423 `Retry-After`); catalog watch outage/expired staleness fails closed with last-good catalog retained/alerts; `--order-entry inline` rejected; pending intent durable across BFF pod death and any-replica status polling; listen-key expiry closes all pods' sockets; rate/private limiter aggregate behavior documented/tested; draining pod stops accepting and closes sockets within grace; unauthenticated/admin service command and cross-user `user_id`/route forgery rejected; u64 JSON is string-encoded in BFF responses/cursors/status URLs. |
| History aggregation & cursors | Single-family user history reads owning shard only; cross-product wallet/transfers and multi-underlying options fan-out merges deterministically with per-section route stamps/barriers; route-stamped cursors reject stale/source-route cursors after migration; partial/failure policy; public market data unaffected; operator/projector reads page per shard; no cross-shard `seq` comparison. |
| Debate P0/P1 fixes | R1 receipt proof (signed or catalog-generation-validated source read, fenced-source reads/export); R2 router control group/journal + per-shard `PostingReceipt` recovery/reopen reads; R3 graded close-only/reopen proof; R4 spot/options posting pre-validation contract + undo journal + property test (two single-side postings equal two-sided); R5 user-scoped bounded dedupe schema/export/digest; R6 journal-decoupled slow shard + honest target-router stall; R7 no mandatory empty cursor writes + batching/watermark; R9 draining/fenced command matrix + prepared ADL blockers + fenced-range posting error; R10 posting/terminal-settlement interleaving property test/late-fill never-negative; R11 atomic transfer steps/payload conflict/abort-after-Sent/retention; R12 negative local Fee allowed and fee asset/role tested; appended `SetBridgeBackingObservation`/field-change rule. |
| Second-review enhancements (E1–E14; E12 gates) | Catalog fail-closed/bootstrap-timeout/last-good staleness and ConfigMap-mirror non-authority (E2); reference epoch/digest convergence and missed-broadcast blocking (E1/E11); journal pin retention/pruning/activation gate and binding watermark (E3); staging byte cap, shadow overlay atomic finalize, abort drop (E4); non-order hold/incomplete posting blockers and continuous re-evaluation (E5); decommission residual-balance sweep, receipt-proofed insurance transfer, `BadDebt` claims summed by projector (E6); planner skew/headroom/staging/journal/BFF capacity checks (E7); abort E+2/retry epoch monotonicity (E8); admin/operator RBAC, internal listener auth, signed/read-verified receipts, export/staging encryption/ACL, audit actor/WORM sink (E9); journal-barrier family backup and fail-closed partial restore (E10); new catalog/reference/pin/staging/decommission/BFF metrics and `LedgerReferenceConflict`/`LedgerRouterJournalPinNearRetention`/`LedgerShardDecommissionBalanceRemaining` alerts (E11); transfer migration after `Received` (E13); posting-receipt retention across release (E14). |
| Performance/scale | Cross-shard posting p99/lag at 10 shards × targets; router journal throughput/per-shard watermark overhead (no O(S×T) empty writes) and pinned-retention headroom; migration export/import throughput/freeze window on 1M-row/per-position fixtures including staging byte cap/backpressure and shadow finalize; skew/top-K planner carve-out planning; read budget cancellation; snapshot size/restart with sharding metadata including reference/staging/pins; BFF route lookup/fan-out latency, spread mode and HPA socket drain/reconnect; catalog stale/fail-closed overhead; no regression on one-shard path. |

---

## 8. Failure modes, tradeoffs, capacity/SLO, security, open decisions and phased plan

### 8.1 Failure modes

| Failure | Behavior / mitigation |
|---|---|
| Voter/leader crash | OpenRaft quorum continues; restarted voter catches up from WAL/snapshot. Migration controller retries idempotent admin commands; leases expire. |
| Shard quorum loss / slow shard | Shard fails closed for writes; its users cannot spend held funds. The replicated router journal lets healthy shards keep applying pages and lets a slow/down shard catch up later; unrelated targets continue. **The target's ordered router stream still stalls globally if the router control group has no quorum** (honest limit, R6); a merely slow shard does not stall the stream while the journal retains backlog. If the journal backlog is exhausted, graded close-only applies to the lagging shard's orders/systemic breach, not blindly to every shard; migration cannot fence/activate without quorum and stalls. |
| Catalog stale/split-brain | Family and BFF catalogs have one writer; ledger shards enforce ownership/fence epochs in replicated state; stale BFF/edge/routers get `WrongShard`/`StaleEpoch`, refresh once and retry idempotently or fail closed; reverted catalog revisions are rejected. A stale BFF catalog cannot authorize a ledger write. |
| BFF pod loss / HPA scale-down / BFF shard rollout | Stateless replicas drop sockets/requests; edge sends new traffic to any ready replica (same or fallback shard); clients reconnect and resync/snapshot from ledger/engine/shared KV; pending intents/outbox/leases remain ledger-side; drain closes sockets with 1012 within grace; no data migration or ownership handoff. |
| BFF catalog stale / edge route change | Edge/BFF reload by monotonic revision; new requests route to the new shard; in-flight writes get ledger fence errors/refresh; private streams get resync or reconnect; rollback of edge route is stateless. If a BFF shard has zero ready pods, edge can statelessly fall back to another ready BFF shard. |
| Private listen key/replay across pods | Listen keys live in shared NATS JetStream KV and revocations fan out on `<bucket>.revoked`; a new pod validates/deletes sockets. Reconnect replay uses engine window or gives `RESYNC`+`SNAPSHOT`; local replay rings are not an ownership guarantee. |
| Migration crash/partition | State table in §5.6: resume from catalog + shard `migration_status`; pre-activation abort unfreezes; post-activation completes forward. BFF/edge catalog reload is idempotent; stale cursors get `stale_cursor`/resync. |
| Incomplete cross-shard posting | `FillCompletion` in the replicated router control group is incomplete; journal retries the missing side and `PostingReceipt` proves applied sides; graded order/user block first, target-wide close-only on systemic breach; projector flags clearing imbalance; operator reconciles and reopens only with verified completion or explicit compensating posting (R2/R3). |
| Cross-shard transfer stuck | Durable source/target records; coordinator retries; pending/stuck alerts; user transfer remains pending/not double-credited; migration drain blocks it. |
| Bridge backing mismatch | Durable transfer table + idempotent legs; coordinator broadcasts backing observation; under-backed/stale blocks new risk (`bridge_not_backed`) while cancels/reductions continue. |
| Funding/expiry shard misses broadcast | Shard keeps older reference epoch and rejects dependent risk (`stale_*`); coordinator retries broadcast/page; completion only when all shards done. |
| Insurance sub-pool depleted | Local shortcut first; shortfall/claim recorded against clearing; coordinator ADL/clawback/rebalance; no negative user balances; alerts. |
| ADL coordinator crash/timeout | Prepared ADL/backstop orders canceled idempotently; local waterfall fallback; duplicated `decision_id` safe; operator retry. |
| Range skew/hot user | Planner detects envelope/hot range; carve-out moves hot users; target/source concurrency limits; admission/read budgets per shard. |
| Reserved user misconfiguration | Catalog/bootstrap rejects a range containing pinned user IDs or overlapping entries; shard config rejects duplicate/missing coverage. |
| Superseded/replayed engine events | Per-shard dedupe (`seen_fills` user-scoped/moved) + page cursors; barrier cursors prevent replay before cutover; gaps still close-only. |
| Backup restored with stale catalog | Catalog epoch/range check rejects old shard writes; restore procedure requires family-consistent snapshot/epoch. |

### 8.2 Tradeoffs

- **Correctness/atomicity vs availability:** same-shard fills stay atomic; cross-shard fills/transfers rely on idempotent sagas and eventual reconciliation. This avoids 2PC on the hot path but requires completion records, projector checks and close-only gates.
- **Contiguous ranges vs uniform balance:** carries split/carve cost and potential skew; hot-user carve-outs and planner rebalancing mitigate. Hash is rejected because it defeats explicit migration/audit and ordered sweeps.
- **Cancel-drain vs open-order handoff:** cancel-drain is deterministic and safe but impacts users with resting orders; `block` mode is slower; live order handoff is deferred.
- **Reference broadcast vs per-shard ownership:** broadcasting deterministic config/epochs keeps local validation fast and avoids cross-shard reads on risk checks; requires idempotent monotonic sync and a coordinator/reconciler.
- **Per-shard insurance pools vs a hub shard:** local sub-pools keep liquidation/expiry decisions atomic/local and preserve per-shard zero-sum; global coverage needs rebalancing/clawback coordination. A hub would centralize pools but add cross-shard synchronous draws/2PC-like dependencies.
- **Per-shard sequences vs global sequence:** local seq avoids a global allocator but makes `min_seq`/history shard-scoped and requires resequencing on import; this is accepted and reflected in APIs.
- **Router empty-cursor fan-out:** mandatory page-aligned cursor writes on every shard are simple but add O(S×T) empty replicated entries and couple availability. The revision replaces them with the replicated per-family router journal + per-shard applied watermarks/piggybacked `AdvanceCursor` batches (R6/R7); the trade-off is a small control group and journal retention/backlog management instead of empty shard writes.
- **BFF sharding vs stateless HPA:** sharding the BFF into per-range Deployments/HPA improves isolation, locality, capacity control and rollout blast radius, but adds edge/catalog routing and per-shard capacity headroom. It does **not** reintroduce shard ownership: replicas are interchangeable, edge can fall back across BFF shards, and no user/session/pending state moves. The costs are shared-store requirements (listen keys, rate/socket accounting, optional replay/fan-out) and more pods/watchers to run; the benefits are horizontal scale per range without sticky sessions and a routing/rollback surface independent of ledger migrations.
- **Cross-shard history consistency:** a merged wallet/history view is per-section eventually consistent (each shard has its own barrier/seq); route-stamped cursors make migration discontinuities explicit (`stale_cursor`/resync) rather than pretending a global order.

### 8.3 Capacity and SLO considerations

- Use the `#43` per-cell envelope and 80% split trigger; add shard-migration/reference metadata overhead
  and per-user dedupe indexes to the sizing. Re-run spot 1M/10M-row and perp 1M-position/options
  1M-position benchmarks with sharding metadata enabled before publishing a production envelope.
- Planning targets to be measured: migration drain freeze for a carve-out/small range p99 ≤ 60 s
  (excluding long quarantine/expiry/sweep blockers); range export/import throughput configurable
  with bounded chunks/backpressure; cross-shard posting lag p99 ≤ 1 s and alert > 5 s; router page
  routing flat at 10 shards (existing perp fixture reports ~0.3–0.4 ms p99 at 1 and 10 cells;
  re-measure with spot/options and broadcast cursors); one-shard router overhead ≤ a few percent;
  per-shard read budgets/apply p99 remain within `#43` bounds; projector clearing reconciliation
  lag alert threshold.
- Per-shard memory/snapshot/restart budgets are product-specific as in `#43`/`PERPETUAL_SCALE_AUDIT`;
  migration staging is bounded (chunks capped, staging excluded from hot indexes, aborted/dropped
  on failure), and source export uses checkpoint/range scans rather than cloning the whole cell.
- **Capacity, skew and migration headroom (E7):** split/rebalance decisions use measured
  per-shard envelopes (rows, snapshot/`LedgerStore` bytes, apply/read budgets, outbox/live
  orders, open positions, sockets) rather than user counts, and require at least 20% headroom
  after the planned move plus staging/receipt/journal-pin overhead. The planner tracks top-K
  user/range share of rows, positions, events and sockets; sustained skew above threshold
  triggers a carve-out under R8 hysteresis/cooldown, and a single user that alone exceeds the
  envelope gets a dedicated shard instead of repeated splits. Migration budgets export/import
  rate and `max_staging_bytes` so foreground `#43` envelopes hold; journal retention covers
  `max(engine window, outage catch-up SLO, pinned migration window)` with headroom; at most one
  migration per target by default (configurable), scheduled operator-approved (O16). BFF shard
  sizing is separate: per-pod socket/watcher/poll ceilings, min replicas ≥ 2 where socket
  continuity matters (O22), node headroom for HPA max, catalog validation of BFF ranges, and
  spread mode as the no-edge/edge-failure fallback.
- **BFF tier planning targets (proposed):** catalog publish→edge/BFF reload p99 ≤ 5 s (stale
  entries self-correct via one refresh/retry); cached route resolution overhead ≤ 1 ms; private
  reconnect + snapshot/resync p99 ≤ 2–3 s on a healthy replica; HPA scale-up readiness within the
  normal pod startup budget and SIGTERM drain within `terminationGracePeriodSeconds` (rendered
  30 s: 5 s preStop + up to 15 s server drain; tune with PDB/HPA scale-down 300 s); zero
  lost/duplicated intents; history fan-out p95
  ≤ 250 ms for a user across ≤ 10 family/underlying shards (per-shard timeout bounded); per-BFF
  shard HTTP p99 no worse than current single-Deployment baseline at the same concurrency, with
  `--max-inflight-requests` admission kept. Re-measure with two BFF shards/HPA replicas and
  active private sockets before setting production defaults.

### 8.4 Security and authorization boundaries

- Ledger/BFF APIs remain trusted-network internal services behind the authenticated gateway (#40a
  production auth is a prerequisite). The gateway must supply the authenticated `user_id`; the
  ledger validates that a user-scoped request's route stamp matches the command's `user`, and that
  reserved/pinned IDs cannot be used as user accounts.
- Catalog/migration/export admin APIs are control-plane/operator only (E9): Kubernetes RBAC and
  NetworkPolicy restrict shard admin commands, export streams and staging import to the migration
  controller/operator identities; the manager GUI exposes guarded actions/audit, and node console
  stays read-only. Mutating migration/catalog actions require an explicit operator/service role
  and are rejected on the public/user listener; the shard admin surface listens on a separate
  internal port protected by mTLS or equivalent service identity and NetworkPolicy.
- Coordinator/router/worker commands (`ReceiveCrossShardTransfer`, posting retries, `DebitInsurance`/
  `CreditInsurance`, risk decisions/reference broadcasts) are accepted only from authenticated
  service identities (mTLS/workload identity or signed command), never from a BFF or arbitrary
  engine client. Verifiable receipts bind `(family, source shard/generation, seq, fence epoch,
  payload digest)`: either the target reads/validates the source-applied state while the source is
  reachable/frozen, or checks a signature/MAC from a per-family-generation key rotated on shard
  generation/retire. Receipt/reference epoch conflicts fail closed and alert.
- Audit records include the authenticated actor/service identity, request id, migration id,
  digests and outcome, and are shipped to an append-only/WORM sink; gaps or failed audit delivery
  alert and block unauthenticated/unaudited admin progress where policy requires. Backups,
  receipts and journal segments use the same access control and checksums as exports.
- Migration export bundles and target staging/import data contain private user data (E9):
  restrict storage/access with least-privilege service identities and short-lived download
  paths, encrypt at rest/in transit where required (object-store/PVC/KMS envelope encryption),
  retain only the configured window and verify deletion after expiry, and keep user data within
  the family's region/jurisdiction (catalog validates target shard placement). Do not put raw
  export bundles, staging rows or listen keys in ConfigMaps, status objects, logs or metrics.
- Route stamps are authorization/consistency metadata, not a substitute for auth; a malicious
  client cannot choose another user's shard because the BFF derives `user_id` from auth and the
  ledger rejects mismatches (`WrongShard`/range check). The gateway strips/ignores any client
  supplied `user_id`/`userId` header except in explicitly enabled demo mode; the BFF trusts
  identity only from the authenticated gateway (mTLS/service identity), and direct BFF pod
  access is blocked by NetworkPolicy. Pinned/reserved system IDs cannot authenticate as ordinary
  users or submit user commands.
- Console/operator reads can span shards; user-facing reads are always scoped to the authenticated
  user's shard/state. Backup artifacts and audit logs are access-controlled and checksummed.
- **BFF/edge:** the authenticated edge/gateway (#40a) owns user authentication and supplies the
  authenticated `user_id`; the BFF catalog/edge route is control-plane/operator metadata and cannot
  be used by a client to pick another user's shard or data. A malicious client submitting a
  different `user_id`/`userId` must be rejected by the auth layer/BFF; demo unsigned `userId` is
  not a production auth mechanism. Listen keys are bearer tokens stored in the shared NATS KV
  (never logged), validated on every private socket, and revoked/expired across all replicas;
  same-origin checks and the shared private-socket/rate limits remain. BFF pods run as non-root,
  read-only root filesystem, no Kubernetes service account token, NetworkPolicy-restricted to edge,
  target engines/ledgers, NATS and observability. Settlement/engine writes remain ledger/worker
  service identities; a compromised BFF pod still cannot forge a ledger `RouteStamp`/fence bypass.
  Admin relocation/rollout of BFF shards and catalogs is guarded by control-plane auth/audit.

### 8.5 Open decisions and recommended defaults

| ID | Decision | Recommended default |
|---|---|---|
| O1 | Catalog authority/schema | New `LedgerFamily` control-plane object/API (single writer, CAS/revisioned CRD/manager API authoritative; rendered ConfigMap/JSON mirror only when small/digest-verified); never connect ledgers directly to etcd. Reject reverted/malformed/digest-mismatched revisions and fail closed on catalog staleness (E2). Approve exact CRD/shape before implementation. |
| O2 | `LedgerStore` prerequisite | Land `#43c` (or at least range-keyed snapshots/export on `LedgerStore`) before multi-million-row migrations; allow in-memory reference for small cells/drills. Implement spot first, then perp, then options. |
| O3 | Route stamp placement | Replicated appended `Routed { stamp, command }` wrapper plus gRPC metadata; validate in every state machine; keep old commands valid in single-shard mode. |
| O4 | Ranges per shard | Allow a shard to own a sorted set of ranges (coalesce adjacent); default contiguous split; document range-list semantics in catalog. |
| O5 | Open-order handling | Default cancel-and-drain with explicit `block` policy; live open-order handoff deferred until a separate binding/order-migration design proves safe. |
| O6 | Sequence resequencing on import | Deterministic target sequence block; reset `terminal_watermark=0`; retain source seqs only in audit/export. Confirm canonical digest excludes remapped sequence fields. |
| O7 | Cursor/binding import and router journal | Initialize all-target barrier cursors and terminal mappings in `FinalizeMigrationImport` after `ApplyMigrationImportBatch`; adopt the replicated per-family router control group/journal with barrier `PinJournal`, per-shard applied watermarks and no mandatory empty cursor writes from v1 (R6/R7/E3/E4). Confirm journal retention/backlog SLO and control-group release management. |
| O8 | Insurance pooling | Per-shard `Insurance(pool)` sub-ledgers + family coordinator/rebalancer (or pinned backstop vault); choose pre-funding share and claim/rebalance cadence. |
| O9 | Cross-shard perp ADL | Target full prepare/activate auction coordinator; allow local-shard ADL + global waterfall as an explicit interim flag only with sign-off and acceptance tests. |
| O10 | Cross-shard user transfer | Reserve→send→receive→complete through clearing; user-visible pending status; no hidden netting. Define latency/UX before enabling. |
| O11 | Reference sync transport | Broadcast idempotent product commands with monotonic `reference_epoch`/payload `digest` from control plane/workers; reject lower-epoch/conflicting-digest observations (`StaleReference`/`ReferenceConflict`) and block dependent risk until caught up; target validates digest at bootstrap/import (E1). |
| O12 | Drain UX/SLO | Migration freezes only the affected range; default cancel working orders; publish freeze SLO and operator approval/automation policy. |
| O13 | Reserved/system IDs | Pin escrow/backstop/reserved IDs to designated shard(s) in catalog; reject overlap and client use. Decide whether the pinned block is `u64::MAX - k..=u64::MAX` or explicit ids. |
| O14 | Options family key | One family per underlying `OptionLedgerService`; a user is in one shard per family. Multiple underlyings aggregate at BFF; cross-underlying margin remains out of scope. |
| O15 | Snapshot/backup family format | Reuse per-shard `raft-backup` + a family manifest/catalog bundle; export migration bundle as checksummed streaming object; exact version numbers per product as implemented. |
| O16 | Migration automation | Operator-approved plans first; automate rebalancer only after all migration/fault drills pass and SLOs are measured; include R8 hysteresis/cooldown/cost model and user migration notice. |
| O17 | BFF shard catalog and CRD shape | Add a single BFF catalog (global user-ID half-open ranges, generation, per-shard autoscaling/Service/Ingress, monotonic revision) under `OrderSystem`/control plane; default one shard `[0,2^64)` preserves current mode. Decide whether to migrate existing inclusive `userIdMin`/`userIdMax`/alias Ingresses or keep them as compatibility metadata; decide BFF shard ranges aligned to which ledger family (locality only, never correctness). |
| O18 | Edge/auth routing | Use the authenticated gateway (#40a) or an L7/Ingress route generator backed by the BFF catalog to resolve `user_id → BFF shard`; keep base host and no client shard selection/409. Define WebSocket handshake routing (shared listen-key lookup / signed user token) and stateless edge fallback to any ready BFF shard when the home shard has no ready pods. |
| O19 | Cross-pod private replay and event fan-out | Default to reconnect-safe `RESYNC`+`SNAPSHOT` / engine-window backfill on any pod; optionally add a shared NATS JetStream per-user replay ring and/or one shared target/options event feed fan-out (avoid N× engine/ledger polls at high BFF replica count). Neither is a per-user ownership lease. |
| O20 | Shared listen-key, rate-limit and socket-limiter backend | Make shared NATS JetStream KV listen keys + revocation bus mandatory for multi-replica/sharded BFF mode (process-local only dev); decide whether per-identity REST rate limits and aggregate per-user private-socket caps move to a shared store or edge enforcement so HPA/sharding does not multiply limits. Document per-pod ceilings vs aggregate guarantees. |
| O21 | Cross-shard history cursor/partial policy | Opaque route-stamped cursor + explicit `stale_cursor`/resync vs stable keyset IDs across migration; default failure policy for multi-section reads (all-or-nothing retryable 503 vs optional `X-Partial`); projector/global-view paging; response route/barrier metadata. |
| O22 | BFF shard HPA/availability policy | Per-shard HPA metric (CPU 70% default plus optional RPS/active-socket metric), min replicas per shard (recommend ≥2 when socket continuity matters), PDB, edge fallback/spread-mode behavior, lifecycle drain codes/grace, node headroom for HPA max, and whether per-shard Deployment or shared template is rendered. |
| O23 | Intent/order ID uniqueness and status lookup | Require globally unique intent/order IDs or deterministic `(user,target,client_order_id)` IDs/nonce across BFF shards/pods; include owner user/route in `status_url`/lookup; cancel/amend/status reject missing route key; define directory/projector lookup for admin IDs. |

### 8.6 Phased implementation plan and reuse/gaps

| Phase | Scope | Exit gate |
|---|---|---|
| **M0 — Design sign-off** | This document + link updates; resolve O1–O23; resolve the debate P0/P1 findings listed in §10 (R1 receipt proof, R2 durable completion/journal, R3 graded close-only/reopen, R4 posting contract, R6 journal-decoupled apply) and assign the second-review E1–E14 gate items (§11) before any implementation is enabled. | Review signs off on family catalog/route stamp, drain/cancel default, resequencing, per-shard pools, cross-shard coordinator policies, router journal, data-governance/security boundaries, and the stateless sharded BFF/edge contract. |
| **M1 — Foundations (reuse `#43c`)** | `LedgerStore`/range-keyed snapshots (land `#43` single-group first and measure the envelope); `ShardConfig`/catalog/route stamp; reference sync; new read/admin keys; feature gate; per-user bounded dedupe schema/export/digest; router control group/journal skeleton + `PostingReceipt` read keys; family backup manifest; single-shard no-op tests; BFF catalog/edge route schema (single-shard default, feature-gated) + shared NATS listen-key requirement. | Single-shard behavior/benchmarks unchanged; catalog/fence state-machine property tests; catalog fail-closed/revision/digest rules and JSON u64 schema tests; reference epoch/digest fencing; staging byte cap/shadow finalize skeleton; snapshot/backup round trip incl. old snapshot load with default shard config and family journal-barrier manifest check; BFF single-shard regression unchanged; debate P0 fixes and E1/E2/E4/E10 foundations covered by unit/property tests. |
| **M2 — Spot two-shard slice** | Spot router + `ApplySpotPostings`/bindings + shared posting validation contract/undo journal; clearing cross-shard fills via router journal/postings receipts; cross-shard user transfer with source receipts; bridge routing with pinned escrow and appended backing-observation command; shadow split/carve migration drill (in-memory/small + `LedgerStore` benchmark); BFF sharded rollout pilot (one/two BFF shards, edge route, HPA, private drain/resync, route-stamped history cursors, inline disabled). | Two/three-shard lab: cross-shard fills, router/leader-kill + slow-shard journal catch-up, journal pin/activation gate, graded close-only/reopen, transfer retry/receipt forgery rejection and migration-after-Received completion, posting-receipt retention, migration at every phase/rollback/reverse incl. abort E+2/retry epoch monotonicity, shadow finalize/atomicity and decommission balance sweep/`BadDebt`, digest/invariants/zero-sum; BFF HPA scale-down/pod-kill stream reconnect, spread mode/no-edge fallback, any-replica status/pending intent durability, cross-shard history merge/cursor. |
| **M3 — Perp slice** | Port existing D21 router/postings to catalog generations/router journal; sharded funding broadcast/sweeps; per-shard insurance + receipt-proofed rebalance/claims; cross-shard liquidation/ADL coordinator + fallback waterfall (interim flag if deferred per O9); bridge; migration with positions/conditionals/liquidations/funding; backstop pinning. | Perp two/three-shard integration + leader-kill + mass-liquidation/funding/shortfall/ADL drills; migration with open positions/prepared ADL blockers; no zero-sum/shortfall regressions. |
| **M4 — Options slice** | Options router + `ApplyOptionPostings`/bindings (per-side validation contract/property proof); reference broadcast (contracts/policies/checkpoints/expiry records); per-shard paged expiry settlement + coordinator; risk/liquidation across shards; bridge; migration with positions/`Settling` blocker; multi-underlying history fan-out. | Options two/three-shard lab: cross-shard fills, risk gates, expiry settlement exactness/idempotency, migration/rollback/fault injection, history cursor/resync. |
| **M5 — Operations & automation** | Control-plane `LedgerFamily`/BFF-shard CRD/API/GUI, migration controller, planner/rebalancer with hysteresis/notice, operator CLI/runbook, family backup/DR, metrics/alerts/dashboards, scale/SLO benchmarks. | Planner split/merge/carve dry runs; automated migration only with approval gate; documented SLOs and operator drills pass; `check-docs`/runbooks updated. |

**Reused from `#43`/current code:**
`LedgerStore`/checkpoint direction, contiguous user-range cells and per-cell clearing accounts,
pre-trade holds/idempotent posting contract, perp D21 `PerpRouter`/`RouterBinding`/
`ApplyPerpPostings`/`BindPerpOrder { cell }`/binding log/cursors, `ClaimOutbox` leases/outbox
recovery, per-product state machines/snapshots/state digests/backup drill, bridge worker/idempotent
transfer table, existing expiry/funding/liquidation decision idempotency.

**Gaps to build (called out so `#43e` estimates include them):**
family catalog/control-plane resource + migration controller; replicated shard scope/epochs/
`Routed` wrapper and error codes; range export/import bundle + chunked staging + resequencing +
logical digest; user-scoped bounded dedupe keys/indexes and barrier cursor/binding import;
replicated per-family router control group/journal + per-shard `PostingReceipt`s + applied
watermarks; spot/options router + postings + binding logs + pre-validation/undo contracts;
per-shard insurance sub-ledgers + coordinator rebalancing/claims with receipt proofs;
cross-shard transfers with source receipts; cross-shard perp ADL prepare/activate and risk
clawback; sharded funding/expiry/bridge coordinators; family backup/restore manifest at a
journal barrier; catalog fail-closed loader/digest validation; reference epoch/digest fencing;
shadow-apply overlay/atomic finalize; journal pin/binding-watermark/gate; `BadDebt`/decommission
sweep; BFF catalog + edge/gateway user-range routing + spread/no-edge mode + per-shard
stateless Deployment/PDB/HPA rendering + shared listen-key/limit/replay semantics + route-stamped
cross-shard history cursors/aggregation + BFF drain/readiness/SLO drills; authorization/audit
and export-encryption controls; performance/fault-injection matrix. The debate recommends piloting on spot after `#43` single-group storage,
not starting perp/options cross-shard settlement/ADL complexity in v1.

---

## 9. References

- [`LEDGER_USER_SHARDING_DEBATE.md`](./LEDGER_USER_SHARDING_DEBATE.md) — adversarial review
  (R1–R12 available in tree; ends at `<!-- PART3 -->`) whose verdict is directionally right, not
  sign-off ready; this revision applies its P0/P1 corrections, adds the stateless sharded BFF,
  and records the second review's enhancements E1–E14 in §11.
- [`LEDGER_USER_SHARDING_ARCHITECTURE.html`](./LEDGER_USER_SHARDING_ARCHITECTURE.html) and its
  provenance sidecar `ledger_user_sharding_architecture.delivery.json` — generated architecture
  overview, including the sharded stateless BFF layer.
- [`GATEWAY_ROUTING.md`](./GATEWAY_ROUTING.md) — current single stateless order-system Deployment
  and deferred gateway; this design keeps its no-manual-shard-URL/no-`409 user_shard` constraints
  while adding catalog/edge routing for stateless BFF shards.
- [`LEDGER_SCALE_DESIGN.md`](./LEDGER_SCALE_DESIGN.md) — accepted `#43` storage/cell/cross-cell/
  shadow-migration design; sizing and deferral triggers.
- [`LEDGER_SCALING.md`](./LEDGER_SCALING.md) — earlier TiKV/MVCC/partition analysis.
- [`spot/IN_MEMORY_ASSET_MANAGEMENT.md`](./spot/IN_MEMORY_ASSET_MANAGEMENT.md) — D6/D7 single writer,
  user-range cells, holds, clearing and projection decisions.
- [`spot/LEDGER_RAFT_IMPLEMENTATION.md`](./spot/LEDGER_RAFT_IMPLEMENTATION.md) — spot ledger
  architecture, state machine, ingestion/dispatch and transport blueprint.
- [`perp/PERPETUAL_DESIGN.md`](./perp/PERPETUAL_DESIGN.md) — D1/D11/D17/D18/D20/D21 perp decisions,
  accounts/chart, bridge, funding/liquidation contracts.
- [`perp/PERPETUAL_SCALE_AUDIT.md`](./perp/PERPETUAL_SCALE_AUDIT.md) — 1M-position/cell sizing,
  event router/cross-cell postings, snapshot and read-budget findings.
- [`perp/LIQUIDATION_AND_FUNDING.md`](./perp/LIQUIDATION_AND_FUNDING.md) — funding sweeps, auction/ADL/
  backstop/insurance waterfall evidence.
- [`options/OPTIONS_SYSTEM_DESIGN.md`](./options/OPTIONS_SYSTEM_DESIGN.md) and
  [`options/OPTIONS_MARGIN_AND_LEVERAGE.md`](./options/OPTIONS_MARGIN_AND_LEVERAGE.md) — options
  ledger, contracts, margin/Risk checkpoints, settlement and expiry design.
- Current implementation contracts: [`ledger/README.md`](../ledger/README.md),
  [`perp_ledger/README.md`](../perp_ledger/README.md),
  [`options_ledger/README.md`](../options_ledger/README.md), and [`order_system/README.md`](../order_system/README.md)
  (stateless BFF, `/api/v1`, `/options/v1`, `/eapi/v1`, `/api/v3`, `/fapi/v1`, hubs, listen
  keys, private stream replay, HPA/PDB rendering).

---

## 10. Adversarial review alignment (R1–R12 available in tree)

The in-tree [`LEDGER_USER_SHARDING_DEBATE.md`](./LEDGER_USER_SHARDING_DEBATE.md) is a principal
distributed-systems review of this design; its verdict is **directionally right, not sign-off
ready** and it recommends landing `#43` single-group `LedgerStore`/checkpoint/range-keyed export
first, measuring, and piloting user-range sharding on spot rather than leading with perp/options
cross-shard complexity. The in-tree document ends at R12 with `<!-- PART3 -->`; later debate
sections (including proposed §10 edits) were not present, so no claims are made about them. The
following findings are incorporated in this revision:

| Finding | Severity / class | Resolution in this design |
|---|---|---|
| **R1** `ReceiveCrossShardTransfer` trusts coordinator assertion and can mint value | P0 safety | §6.3 requires a verifiable source `SentReceipt` (signed or read from source/frozen state) validated against the current catalog generation/fence/seq/fields; target stores it with `Received`; `Complete` returns target proof; source retains receipt/tombstone/export through retention; same proof pattern for `DebitInsurance`/`CreditInsurance` and `FillCompletion` retries (§6.5, §6.4). |
| **R2** `FillCompletion` had no durable home ("projector journal" not built) | P1 prerequisite | §3.4/§6.4 add a replicated per-family router control group owning per-target cursors and durable `FillCompletion` journal + readable per-shard `PostingReceipt`; projector/PostgreSQL is asynchronous read model only. Read/repair keys in §7.2; gap in §8.6; M0/M1/M2 gates. |
| **R3** Missing posting triggers target-wide close-only; reopen lacks proof | P1 design risk | §1.6/§6.4 adopt graded response: per-order/user block first, target-wide close-only only on systemic invariant breach; reopen requires verified both-side completion or explicit audited compensating posting; projector flags but does not gate. |
| **R4** Spot/options postings net-new; "port D21" understates | P1 prerequisite | §6.4 specifies shared posting-validation contract (whole-page pre-validation before mutation, no cursor advance on reject, explicit error codes, idempotent cursor/dedupe, undo-journal coverage for spot/options clearing/transfer/completion rows, spot `Clearing` snapshot/canonical-hash bump, fee asset/role, reduce-only/late-fill rules) and property test that two single-side postings equal the two-sided apply. |
| **R5** User-scoped dedupe cannot be carved from current global keys; retention missing | P1 design risk | §4.2/§4.3/§4.4/§7.2 key `seen_fills` by `(user, role/order_id, event_id)` with bounded ring/watermark anchored to target cursor (spot unbounded global map becomes bounded), `seen_external` by `(user,kind,ref)`, export/import/digest filtering, role disambiguation for two-sided fills, tests. |
| **R6** Mandatory page cursors make one slow/down shard stall whole target; "other shards continue" false | P0 availability | §6.4 adopts replicated router journal + per-shard applied-page watermarks; healthy shards continue applying journaled pages, slow shard catches up from journal; journal retention/backlog alerts; §8.1 documents honest target-router/control-group stall boundary; graded close-only on backlog exhaustion; migration fences/blockers aligned. |
| **R7** O(S×T) mandatory empty-cursor writes deferred | P1 cost/performance | §6.4/§8.2/O7 make watermark/piggyback/coalesced `AdvanceCursor` batches + binding-watermark cache a v1 design decision; no mandatory empty `Apply*Postings` per page per shard; respects 128/256 batch limits. |
| **R8** Hot-range carve-out churn/drain blockers lack hysteresis/notice | P1 trade-off | §3.5 adds sustained-trigger hysteresis, cooldown, carve-out cost model, minimum freeze budget, user-visible migration notice/status; §5.4/§7.3 blockers and timeout/abort/extend behavior; O12/O16 remain operator-approved in v1. |
| **R9** Draining/fenced command matrix, prepared ADL orders, postings-for-fenced-range unclear | P1 design risk | §5.3.1/§5.3.2 add normative per-command matrix for draining/fenced ranges, fatal `FencedRangePosting` for unexpected postings (never silently dropped), per-user range check (other ranges on source continue), prepared ADL/backstop/liquidation orders as drain blockers (§5.4), cancel-at-fence retry semantics. |
| **R10** Posting vs dispatcher terminal settlement ordering/late fills underspecified | P1 correctness risk | §5.3.1/§6.4 require ordered engine-event postings serialized relative to terminal settlement on the order's shard; wait for ordered terminal/amended events; late-fill rule consumes remaining hold then bounded available (never negative, never dropped); per-product matrices + randomized interleaving property tests (§7.5). |
| **R11** Transfer step atomicity/payload-equality/abort-after-Sent/retention gaps | P1 correctness risk | §6.3 makes each state transition one atomic Raft entry, `Begin` idempotent with payload equality (`TransferConflict` on mismatch), `Abort` rejected after `Sent` in the state machine, source/target completion/tombstone retained through the retention window, same-shard `Transfer` not silently reused, no early record deletion. |
| **R12** Fee/rebate/quote-asset fee policy across shards | P2 defended with caveat | §6.4/§7.5 require posting payload fee asset/role and per-shard tests; canonical validate allows negative local internal `Fee` for maker rebates (only user buckets non-negative + total zero-sum), so new sharding validation must not break rebates. |

**Other debate findings and code-evidence corrections incorporated:** `#43` single-group
`LedgerStore`/checkpoint/range-keyed export is the sequencing prerequisite and spot is the first
pilot (§8.6, §10 above); perp/options cross-shard ADL/expiry remain last/feature-gated (O9, M3/M4).
Every product bumps wire/snapshot; all voters of every shard in a family stop or upgrade together;
downgrade is impossible after the first upgraded write or split; any field-changing command such
as `SetBridgeBacking` gets an appended successor variant (`SetBridgeBackingObservation`) rather
than mutating an existing wire variant (§7.1/§7.2). Code-evidence caveats now reflected: spot has
no `AccountOwner::Clearing`/postings/router bindings and its `seen_fills`/`seen_external` are
global/unbounded; options is two-sided with `Clearing(AssetId)` but no postings/router bindings;
the bridge worker is single-shard; the BFF wraps one `LedgerClient` per target with per-pod caches
and no catalog; submit limits are 128 commands/256 weight/8 entries per write; no durable
PostgreSQL projector exists. The **BFF sharding requirement** extends the debate's BFF evidence
row: the BFF becomes a stateless sharded deployment tier (§3.6, §6.11, §6.12) without reintroducing
stateful ownership/session affinity, preserving HPA and reconnectable private streams.

---

## 11. Second review enhancements (E1–E14)

A second pass over this revision against the in-tree contracts and the rollout rules identified
fourteen refinements. None changes the core range/cell/fence architecture or turns the verdict into
sign-off ready: O1–O23 and the debate P0/P1 items remain open for M0. The debate still ends at R12
with `<!-- PART3 -->`; the items below are this design's own enhancements, not invented debate
sections. Each is integrated inline (tagged where noted) and mapped here for traceability:

| ID | Gap found in the second pass | Enhancement in this design |
|---|---|---|
| **E1** | Family-wide reference broadcasts could be applied out of order, replayed with a new payload, or silently missed on a shard, leaving stale risk inputs. | Every reference state carries `(reference_epoch, digest, payload)`. Shards accept only the next epoch or an identical retry, reject a lower epoch (`StaleReference`) and same-epoch/different-digest (`ReferenceConflict`), and a lease-fenced coordinator is the sole writer; projector/console compares digests; missed broadcasts block dependent risk. Invariant I20, §1 #12, §4.1, §4.5, §5.3 step 2, §6.4, §7.2, §7.4. |
| **E2** | Catalog transport relied on a ConfigMap/JSON file (capped around 1 MiB) and did not define consumer behavior when the catalog is missing, stale, reverted or split-read. | `LedgerFamily` CRD/manager API is the authoritative watchable catalog with single-writer CAS/`expectedRevision`, monotonic revision and digest validation; ConfigMap/JSON is a non-authoritative mirror only. Consumers persist the last good catalog, start not-ready without a valid one, keep serving reads only within a bounded staleness lease, fail closed for unresolvable writes, and reject reverted/malformed/digest-mismatched revisions without replacing the last good copy. Controller failure after activation leaves `CutoverPending` and retries the same write, never rolls back. Invariant, §3.3, §3.4, §7.3, §8.1, O1. |
| **E3** | Journal retention could prune pages from a migration barrier; activation did not verify the journal applied the drain watermark; bindings could be pruned before routers consumed them. | `PinJournal { migration_id, from_cursor }` at fence, released only after cleanup or abort; before `ActivateRange` the controller/target verifies every target's journal-applied cursor is at/after the drain watermark/barrier and that no barrier→activation posting exists for the range (otherwise fatal `FencedRangePosting` aborts/compensates before activation). Shards prune bindings only below the minimum binding watermark. §5.3 steps 4/9, §5.5 rule 6, §5.7, §6.4, §7.2, §7.4. |
| **E4** | A single `CommitMigrationImport` Raft entry could exceed entry/snapshot bounds on large ranges, and staging only in memory could not hold large imports. | Staging is persisted in target `LedgerStore` with `max_staging_bytes`; bounded idempotent `ApplyMigrationImportBatch` entries write an invisible shadow overlay (no reads/indexes/risk/outbox/router visibility); one small atomic `FinalizeMigrationImport` is the only visibility/validation point; batches retry by `(migration_id, chunk_index)`, abort drops shadow/staging. §5.1, §5.2, §5.3 steps 6/7, §5.5 rules 2/3, §5.6, §7.2. |
| **E5** | Drain blockers omitted non-order holds/withdrawals/suspense and in-flight cross-shard `FillCompletion`/`PostingReceipt` work, and blockers could appear mid-drain without defined behavior. | All listed blockers block `FreezeRange` rather than being exported; blockers are re-evaluated continuously (a sweep/expiry starting during drain pauses the fence as `Draining`, not an abort); visibility includes per-blocker counts. §5.3 step 3, §5.4, §6.3. |
| **E6** | Retiring an empty shard could delete residual clearing/insurance/fee/external balances or leave shortfalls with no legal non-user destination. | Empty-shard decommission requires zero/assigned clearing, receipt-proofed `DebitInsurance`/`CreditInsurance` sweeps, reconciled fee/external/suspense and assigned claims; `DecommissionShard` is idempotent with final `(seq, digest, balances)` and projector confirmation; shortfalls book to an internal negative-allowed `BadDebt(family)`/claim account (never a user balance, global sum projected); never delete with non-zero internal balance, open completion or referenced receipt; never reuse a shard id with retained data. §4.2–§4.4, §5.7, §7.2, §7.4. |
| **E7** | Split trigger had no measured headroom/skew model, migration resource budgets or BFF shard sizing guardrails. | Planner uses measured per-shard envelopes with ≥20% post-move headroom, top-K skew/carve-out rules (R8 hysteresis/cooldown), dedicated-shard handling for a single envelope-exceeding user, staging/journal-pin/export-import budgets, bounded migration concurrency/approval, and separate BFF per-pod ceiling/min-replica/node-headroom/spread-mode planning. §3.5, §8.3, O16, O22. |
| **E8** | Abort could restore service at the same or ambiguous epoch, and a retry could reuse attack/stale stamps from the failed attempt. | Abort before activation commits `UnfreezeRange { epoch: E+2 }` and bumps `catalog_epoch`; `E+1` is never published or reused. A retried migration gets a new id and resolves an epoch from the catalog's monotonic `next_range_epoch` greater than every observed epoch; stale stamps from the aborted attempt stay rejected. §5.3 step 4/epoch rules, §5.6, §7.2, §7.5. |
| **E9** | Security text did not make admin/service identities, receipt proof/keying, export/staging key management or audit guarantees concrete. | Operator RBAC + separate internal admin listener with mTLS/service identity; coordinator/router/receipt/reference commands accepted only from authenticated service identities; receipts are read-verified from source/frozen state or signed/MACed with per-family-generation keys rotated on generation/retire; exports/staging encrypted at rest/in transit, least-privilege/short-lived, purged on retention, excluded from ConfigMaps/logs/metrics; audit records actor/service/request/migration/digests to an append-only sink with gap alerts; BFF trusts only gateway identity and route stamps are never auth. §8.4, §6.3, §6.5, §7.3. |
| **E10** | Family backup could capture only one side of a cross-shard fill/transfer and a restore could serve a half-restored family. | Family backup is taken at a journal barrier, recording per-shard `(seq, journal_cursor, binding_watermark)` plus per-target barrier cursors and the covering router-control journal segment (pages pinned until backup completes). Verify checks catalog partition, digests, cursor match and segment coverage; restore replays to a common applied watermark or refuses to serve (read-only/not-ready alert). Invariant I21, §6.4, §6.9, §7.5. |
| **E11** | New failure states (catalog staleness, reference divergence, journal pin age, staging pressure, decommission residuals, BFF spread/drain) had no metrics/alerts. | Added catalog/reference, staging/shadow/pin, decommission/`BadDebt`, BFF spread/HPA/drain metrics and alerts (`LedgerReferenceConflict`, `LedgerReferenceDigestDivergence`, `LedgerRouterJournalPinNearRetention`, `LedgerMigrationStagingNearCap`, `LedgerShardDecommissionBalanceRemaining`, `LedgerCatalogRejectedRevision`, `OrderBffSpreadFallbackSpike`, `OrderBffDrainOverGrace`). §6.10, §7.4. |
| **E12** | Acceptance/fault/performance matrix did not gate the new epoch/retention/shadow/catalog/security/backup invariants. | Added the second-review test row plus expanded unit/property, migration fault-injection, cross-shard, BFF and performance rows covering catalog fail-closed, JSON u64 strings, reference conflicts, journal pins/gate, shadow batching/finalize, abort epoch non-reuse, decommission/`BadDebt`, transfer-after-`Received`, receipt retention, security and journal-barrier backup restore. §7.5, §8.6 M0–M2 gates. |
| **E13** | A user who migrated between transfer `Received` and `Completed` could leave completion bound to the old shard owner/chain. | Migration moves only terminal completed records normally; if a terminal-only received record moves, `Complete` resolves the current owner from the catalog and binds completion to the record's `(shard, generation, seq)` chain; stale/duplicate retries are rejected/idempotent as defined. §6.3, §7.5. |
| **E14** | `PostingReceipt`s proving an applied fill side could move with the user or be deleted by `ReleaseRange`, breaking repair/reopen after migration. | Receipts stay owned by the applying shard (not moved with users), keyed by `(fill_key, role)` and read by fill key, not user range; `ReleaseRange` retains receipts referenced by an open `FillCompletion` or audit record through the retention window, and the journal pin releases only after cleanup. §4.1, §4.5, §5.7, §6.4, §7.2, §7.5. |

**JSON u64 contract (cross-cutting):** the second pass also tightened invariant I23: every u64
appearing in public catalog/API/WS JSON (user IDs, sequence numbers, epochs, cursors, route stamps
and 18-scale fixed amounts) is encoded as a decimal string, never a JavaScript number, with
contract tests; Rust serde helpers perform the conversion (§1 #14, §2.4, §3.3, §7.5).
