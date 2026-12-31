# In-memory asset management and ledger design

> **Status (2026-12-16): design record and durable decisions; the ledger is implemented.** This
> document was written 2026-12-01 as the investigation/design that led to the `ledger/` crate. The
> current implementation contract (wire **v6**, snapshot **v7**, commands, reads, workers, HA,
> recovery, backup and scale notes) is owned by [`ledger/README.md`](../../ledger/README.md) and
> summarized in [`AGENTS.md`](../../AGENTS.md). Keep this document for the decisions, the
> cross-cell contract, the open items and the rejected alternatives.

**Date:** 2026-12-01 (condensed 2026-12-16)

**Scope:** order-system balances, holds, settlement, persistence and database synchronization.

**Related:** [`FEE_DEDUCTION.md`](./FEE_DEDUCTION.md) §6.6,
[`GATEWAY_ROUTING.md`](../GATEWAY_ROUTING.md),
[`MATCH_RESULTS.md`](../MATCH_RESULTS.md), [`STORAGE.md`](../STORAGE.md),
[`LEDGER_RAFT_IMPLEMENTATION.md`](./LEDGER_RAFT_IMPLEMENTATION.md),
[`LEDGER_SCALE_DESIGN.md`](../LEDGER_SCALE_DESIGN.md),
[`ENGINE_WRITE_OWNERSHIP.md`](../ENGINE_WRITE_OWNERSHIP.md),
[`order_system/src/freeze.rs`](../../order_system/src/freeze.rs).

## 1. Decisions at a glance

The matching engine is deliberately balance-agnostic; the order system only estimated freezes before
the ledger existed. The adopted design is a **single-writer, event-sourced, double-entry ledger core
per cell**, replicated by OpenRaft:

1. **Authority:** an in-memory ledger state machine; one writer applies an ordered command stream
   with no locks, database reads or database writes on the hot path.
2. **Durability:** the OpenRaft log (reusing the engine's segmented WAL) plus state-machine
   snapshots; a command is acknowledged after quorum commit, not a database transaction.
3. **Database is a projection:** an asynchronous projector tails committed entries into PostgreSQL.
   It may lag, be rebuilt or be unavailable without blocking trading until retention/disk
   watermarks.
4. **Holds are double-entry transfers:** available → held on reserve, release on cancel/expiry/reject,
   consume on fill; every asset sums to zero across user, external, fee, suspense and clearing rows.
5. **One ledger per cell:** v1 is one cell owning the whole user base. Scale-out is by **user-range
   cell** (D7), never per asset or symbol; a fill inside a cell is one atomic entry.
6. **HA is Raft from the start:** 3 voters in production (5 for a larger domain), 1 voter for
   development; the leader is the single writer and followers apply the same log. There is no
   separate standalone/standby production path.
7. **Clearing is a ledger client:** it consumes fills/instructions, owns policy and submits
   idempotent commands (`SettleFill`/`SettleBatch`, adjustments); it is not a second ledger.
8. **Place is transactional at the ledger boundary, not across services:** `PlaceIntent` reserves
   funds, creates the durable order intent and writes the submit-outbox record in one command;
   engine submission is a separate idempotent step driven by the outbox (no 2PC).

**What not to do:** no synchronous DB transaction on Place/Cancel; no async write-behind as the only
durability; no unsynchronized per-user/symbol balance shards; no active-active ledgers; no balances
in the matching engine; no unlinked reserve→engine call; no 2PC/XA between ledger and engine.

**Decision history (rejected/not-now):**

- Rejected: synchronous/group-commit DB on the hot path, 2PC ledger+engine, per-user shards with
  2PC or saga without holds, per-asset/per-symbol primary shards, CDC from DB, dual write,
  periodic snapshot only, in-process/sidecar ledger, shared library+shared log, DB-function ledger,
  status-quo estimates, engine-hosted balances, manual after-the-fact clearing, CRDT/eventual
  balances, end-of-day net settlement as admission, omnibus-only custody.
- Not chosen now: TigerBeetle/Formance (borrow two-phase/pending semantics, not the external
  dependency); Kafka/NATS as the primary ledger transport (a durable event bus is an alternative
  for cross-cell fan-out). Revisit if build-vs-buy or a durable bus becomes a requirement.

## 2. Durable decisions (from the original §5.4–5.12)

| Axis | Decision |
|---|---|
| Authority / topology | **D6** one ledger core per cell, implemented as an OpenRaft group; v1 one cell |
| Scale-out key | **D7** user-range cells with pre-trade holds and per-cell clearing accounts |
| Durability | **B3** Raft log + state-machine snapshot, one-node Raft for development |
| Reuse | MatchEngine OpenRaft patterns: type config, `LogStore`, gRPC transport, read policy, client, cluster tests |
| Holds | **E1+E3** available/held buckets plus explicit hold records |
| DB sync | **F1+F2** async WAL/committed-entry projector plus an outbox table |
| Deployment | **G3** separate ledger service; stateless BFF/clearing/API tiers; fixed 3/5-voter core |
| Clearing | ledger client with settlement/read API; clearing owns policy, ledger owns balances/postings |
| Place transaction | `PlaceIntent` = reserve + intent + outbox in one ledger command; engine submit is an idempotent saga step |
| K8s scaling | HPA stateless tiers; fixed Raft core per cell; user-range cells for scale; partitioned projector |
| Read consistency | per-user snapshot with `seq`; read-your-writes `min_seq` barrier; DB for history only |
| Settlement timing | real-time per fill; net/batch settlement only as a downstream report or `SettleBatch` |
| Tenancy | one ledger per cell; a cell owns a user range; tenants are user IDs within it |

### 5.4.1 Scale-out axis: user range, not asset or symbol

A **ledger cell** here means one Raft group and one writer (narrower than a control-plane `Cell`,
which may contain several ledger cells).

- A user's quote balance funds every symbol, so the atomic invariant is per-user solvency across
  assets. With holds committed before engine submission, each side's obligation is already local to
  its cell: at fill time the taker's cell consumes the taker's hold and the maker's cell consumes
  the maker's hold. Each cell books its side against a per-cell, per-asset **clearing account**.
  Clearing may be temporarily negative but is collateralized by the other side's hold and reconciled
  by the projector (`Σ user balances + clearing = 0` per asset); it is never spendable.
- **Why not asset:** every trade would be a base/quote cross-shard transaction and the hot quote
  asset would become a global shard. Asset-domain cells are only for genuinely disjoint custody or
  regulatory boundaries.
- **Why not symbol:** a per-symbol ledger lets a user pass several local checks and collectively
  overspend shared quote funds; a global balance service reintroduces cross-symbol coordination.
- **Cross-cell fill contract:** (1) hold committed in `PlaceIntent` before outbox submission;
  (2) hold released only on a terminal engine event, never on a client cancel request; (3) each
  posting idempotent by `(engine_id, log_index, ordinal)`; (4) per-cell clearing account and
  projector zero-sum check; (5) a down cell catches up from the engine log and its users cannot
  spend held funds meanwhile. Internal user-to-user transfers are the only true cross-cell transfer
  and use a pending/confirm workflow or treasury account off the fill path.
- **Operational prerequisites:** each cell ingestor consumes every engine target and filters by a
  local `sequence → order` index (fill may name the local order in either `order_sequence` or
  `counterparty_sequence`); use a durable bus or sufficient engine event retention when many cells
  lag; store `user_id → cell` rather than hashing so hot users/ranges can move; pair each cell with
  the order-system BFF shard for the same range. The scale-out implementation (including shadow-cell
  migration) is designed in [`LEDGER_SCALE_DESIGN.md`](../LEDGER_SCALE_DESIGN.md) and deferred
  (TODO `#43c/#43e`).

## 3. Current implementation status (verified against code/docs)

Implemented in `ledger/` (wire **v6**, snapshot **v7**; v4/v5/v6 snapshots load, terminal watermark
in v7):

- double-entry accounts/holds, fixed-width commands, `FxHashMap` apply, canonical snapshots and
  state hash; direct reuse of the engine `LogStore`; one-, three- and five-voter OpenRaft profiles;
- gRPC ledger API (`Submit`, `SubmitBatch`, reads), Raft gRPC transport (bidirectional
  `AppendStream`, unary AppendEntries/Vote/PreVote, chunked `InstallSnapshot`, leader transfer),
  membership/bootstrap RPCs, `min_seq` read barrier and follower-preferred reads;
- `PlaceIntent`/`CancelIntent`/`AmendIntent`, bind/reject/expire/confirm, in-ledger outbox,
  `SettleFill`/`SettleBatch`, ordered `ApplyEngineEvents`, replicated engine cursors, fill dedupe,
  unknown-sequence/overflow blocking, target close-only gate, quarantine/rebind/cancel recovery;
- claim/lease dispatcher as the sole engine writer, standalone ingestor/CL1-CL2 settlement,
  per-target ingestor Lease/HPA, `AwaitPending` applied-sequence watch, coalesced `Submit` and
  `SubmitBatch`, archive resync, reconcile CLI, `ledger-probe`, backup/restore digest drill,
  status listener/metrics/console and 3/5-voter lab profiles.

Not implemented yet (active/deferred in `TODO.md`): a separate clearing policy service, the
PostgreSQL journal rebuild/reconciliation and DB-failover drill (`#38b–#38e`, `#39c`; #38a
schema/migrations, projection feed and transactional projector batch/checkpoint completed
2026-12-31), an
asset registry, scoped ledger service authorization (`#40a`), generic batched/streaming RPC, and
the `#43` durable-state/user-range-cell implementation. User-facing authorization is postponed
with user management.

## 4. Domain model, holds and posting contract

- **Accounts:** signed double-entry rows for `User(id)` available/held buckets, `External` (deposit/
  withdrawal boundary; negative external is the offset to user deposits), `Fee` (maker/taker fees),
  and `Suspense` (reserved for manual reconciliation). Every asset's rows sum to zero; user buckets
  never go negative.
- **Amounts:** exact 18-scale `Fixed`; no `f64`. Rounding/freeze rounding follows replicated symbol
  precision and tick/lot rules ([`FEE_DEDUCTION.md`](./FEE_DEDUCTION.md) §6.6).
- **Holds:** `Hold` records principal, fee reserve, buffer, remaining, state (`Reserved`, `Bound`,
  `PartiallyFilled`, `Released`, `Settled`, `Quarantined`), order/engine reference and fee policy.
  Holds make partial fills, cancel, quarantine and audit unambiguous.
- **Postings:** `Reserve` available→held; `Release` held→available; `Deposit` external→available;
  `Withdraw` available→external; `SettleFill` consumes holds and credits seller/buyer plus fee
  account (net zero per asset; exact maker/taker fees/fee assets come from the engine event, not a
  recomputation); `AdminAdjust` treasury↔user; `FreezeAccount` rejects new reserves without moving
  balances; `CloseAccount` requires zero available/held and no open orders.
- **Order-intent states:** `PendingSubmit` → `Bound` → fills/terminal; rejected/released;
  `Unknown` resolved by reconciliation/quarantine. Cancel/amend/withdraw use the same intent+outbox
  pattern; cancel releases only on a terminal engine event.
- **Idempotency keys:** place/reserve `(user, target, client_order_id)`; cancel `client_request_id`
  or terminal event id; fill `(engine_id, log_index, ordinal)`; deposit external txid; withdrawal
  request id+txid; admin approval id. Duplicate keys with the same payload return the original
  result; same key with a different payload is a conflict (`409`/rejection). The ledger's generated
  `intent_id` is returned to the client for status polling.
- **API response contract:** `Accepted`/`Pending` (`202` when reserve+intent committed, engine not
  yet confirmed), `InsufficientFunds` (before any intent), `IdempotencyConflict` (`409`),
  `LedgerUnavailable` (`503`, safe to retry same key), `Unknown` (`202`/`409`, poll/retry same key).
  **Rule:** after a durable reserve never return a plain failure inviting a new key; a new key is a
  new order and a second hold.
- **Lost-scenario coverage** (original matrix retained conceptually): crash before commit loses
  nothing; after commit before response retry returns the intent; after `PlaceIntent` before
  dispatch recovery claims the outbox; engine committed but response/bind lost → retry same key or
  query retained `submission:<client_order_id>` then bind/quarantine; engine rejected before release
  → reject/release recovery; fill before bind → parked then settled once; cancel response lost →
  terminal event releases; amend delta released on rejection; duplicate settle idempotent; leader
  failover resumes from committed state; DB projector lag never blocks trading; new-key-after-
  Pending is documented misuse; unresolved intent past dedupe window is quarantined, never blindly
  retried.
- **Engine dedupe caveat:** the engine's fixed 262,144-record `client_order_id` map is independent of
  event retention and can evict a stuck intent. The ledger mitigates this with prompt dispatch,
  pinned live-order submission records, `submission:<key>` lookup and quarantine of stale pending
  records (`--quarantine-after-seqs`, default 100,000) while retaining the hold; a durable/time-based
  engine dedupe and automatic resync remain follow-ups.
- **Fee/rebate accounting:** the ledger posts fees to `Fee`; the business policy for negative/rebate
  rates and a treasury-funded rebate account remains a product decision.

## 5. Ordering, ingestion, reads and concurrency

- **Event ingestion:** one cursor `(engine_id, log_index, ordinal)` per engine target stored in
  replicated state and advanced in the same entry as postings. Only the leader/ingestor proposes;
  followers apply through Raft. Dedupe by event id; a later event is parked, never applied before an
  earlier one. Unknown fill sequence is retried for a 5 s grace (bind/amend race), then a fatal page
  error writes a replicated close-only gate for the target (cancels continue; operator reopens after
  reconciliation); a cursor older than engine retention is fatal, never skipped. The dispatcher also
  compares cursors with `EventsStatus.oldest_event_id`. Archive replay/resync uses `ledger-cli
  resync`; unbound lifecycle events are ignored while an unbound fill still blocks (remaining
  matrix: [`LEDGER_RECOVERY_MATRIX.md`](./LEDGER_RECOVERY_MATRIX.md)).
- **Transport:** gRPC `StreamEvents` by default, JSON `/events` fallback, optional persistent stream;
  the standalone ingestor starts at tail via `EventsStatus`; a durable bus/archive is the operational
  fallback for long outages (`events_bridge` + archive/resync implemented).
- **Dispatch:** the BFF writes intents/outbox; the authoritative outbox is in the ledger (not the
  DB projection). A worker claims records with a replicated short lease, sends the engine write with
  the deterministic dedupe key, binds/rejects/confirms; on unknown outcome it retries with backoff
  and never releases on timeout. Application rejections and amend identity follow the engine
  `Amended` event; operator actions cover quarantine/rebind/cancel/reopen.
- **Reads:** per-user view with `seq`; read-your-writes passes `min_seq` and waits/redirects; history
  comes from the DB projection; strict multi-account reads route through the writer or read at a
  specific seq. A short-TTL BFF cache is only for display, never for admission.
- **Concurrency/performance:** one writer, deterministic apply (no clock/random/network/DB), group
  commit/coalesced `Submit` and `SubmitBatch`, `FxHashMap`, buffer reuse, bounded postcard internal
  RPC. The wire benchmark baseline and hot-path rules now live in
  [`ledger/README.md`](../../ledger/README.md); original local approval was postcard ~33 B / 17 ns
  encode and 16.5 ns decode for `Reserve` vs JSON 98 B / 111 ns / 243 ns, serialization only. HPA
  contract decisions below remain in force.

## 11.5 Kubernetes HPA and the scale-out contract

**HPA applies to stateless tiers, never to the single writer.** Replicating a writer would create
two balance authorities; Raft membership is a consensus operation, not an HPA response.

| Tier | HPA | Primary signal / notes |
|---|---|---|
| Order-system BFF | Yes (min 2) | CPU/RPS/p99; stateless, no balances |
| Clearing/ingestor | Yes per target | per-target Lease; duplicates safe by event-id idempotency; event lag not CPU alone |
| Dispatcher | Yes/shared replicas | replicated claim/lease; pending-outbox lag metric; duplicates safe by deterministic keys |
| Ledger API | Yes | stateless ingress/reads; adding replicas does not add write serialization |
| Ledger core | **No** | PDB (2 of 3 or 3 of 5), anti-affinity/topology spread; vertical scale/group-commit tuning then user-range cell |
| Projector | in-process initially; partition-scoped if extracted | one active consumer per stream/shard; never two tailing the same checkpoint |
| Reconciler / PostgreSQL | No | singleton per cell; vertical/read replicas for DB |

Rules retained: never HPA core replica count as a throughput lever; HPA API not state; projector HPA
only across disjoint seq partitions; clearing target-scoped; dispatcher intent-scoped with short
lease; graceful drain/drain-on-preStop and PDB; custom lag/queue metrics; do not scale a live cell to
zero. When one writer saturates: batch more → vertical/NVMe → add read replicas/follower reads →
split by user range (new cell with its own writer/journal/projector) → never split by asset/symbol
for throughput. Cell routing uses a stored `user_id → cell` map paired with the matching BFF shard;
cross-cell fill contract and event-routing prerequisites are §5.4.1 above.

## 6. Durability, recovery and operational invariants

- **Log/snapshot:** OpenRaft owns vote, committed, membership and purge metadata; the ledger uses
  `LogStore<LedgerTypeConfig>` (`log/NNNNNNNNNN.wal`, segmented, CRC, torn-tail truncation) and
  `snapshot/current.snap` with magic `MRLGSNAP`+version+postcard+CRC, temp→fsync→rename→dir fsync.
  Snapshot includes accounts, holds, orders, intents, outbox, engine cursors, applied log id,
  membership and state hash; the hash covers sorted collections. Breaking field changes bump the
  snapshot version; keep the previous snapshot until the new one is durable; learners install and
  validate snapshots before promotion. The current ledger uses snapshot v7 (v4/v5/v6 load);
  retention/watermark and release rules are in `ledger/README.md`.
- **Fsync and recovery:** default every-append fsync for money; lab may use relaxed settings with a
  warning. A command is acknowledged after Raft quorum commit (each voter's configured WAL policy).
  Recovery replays committed tail after the snapshot, waits for recovery readiness, verifies state
  hash/invariants, catches up engine events (gap → reconciling/close-only, never silent skip),
  reconciles projection and open orders/holds before ready.
- **Failure matrix (invariants preserved):** crash before/after commit; leader crash after commit
  (dispatcher resumes, engine dedupe); quorum loss fails closed; follower lag/reversion uses
  reversion watcher or snapshot catch-up; fill event lost/cursor gap halts new orders; engine
  unavailable holds remain without terminal event; DB projector down/partial batch rolls back and
  replays idempotently; torn snapshot ignored; disk full rejects before log append; split brain
  prevented by Raft; fee/notional overflow or fee exceeding hold quarantines, never overdrafts.
- **Non-bypass invariant:** the ledger is the only order-entry path for enforced targets. The BFF
  must not call engine `/write` after ledger enablement; dispatcher uses outbox + client key. Engine
  write API must be network-restricted to trusted identities (path-level auth is part of the P0
  security gates). Unknown fill sequence is a critical reconciliation break, never guessed. A target
  is not "ledger-enforced" until every order path is cut over and reported in `/ready`. The engine
  HTTP API is plaintext/unauthenticated in the lab; network policy admits only trusted identities
  and the runbook states this limitation. Current enforcement evidence: engine
  `MATCHENGINE_HTTP_WRITES=0`/`spec.httpWrites: false`, spot/perp/options dispatchers as sole
  writers, reconcile/probe CLI.

## 7. Historical investigation record

The original document surveyed database-centric, local-durable, external-ledger, partitioned
in-memory, hold-model, DB-sync and deployment families, compared them on atomicity/durability/audit/
complexity, and recorded why tempting alternatives lose. The shortlist chose B3+D6+E1/E3+F1/G3 with
one-node Raft for dev and separate 3/5-voter service in production. The external survey's primary
references remain the LMAX/disruptor single-writer model, exchange-core balance tables, TigerBeetle
two-phase transfers, Monzo/Formance double-entry primitives, transactional outbox/saga patterns,
Stripe idempotency, Raft and PostgreSQL exact numerics. External sources document patterns, not a
claim that those companies run this exact design; repository docs remain authoritative. See the
original document in git history (`git log -- docs/spot/IN_MEMORY_ASSET_MANAGEMENT.md`) for the full
25-entry reference list, comparison matrix, manifest sketch and appendices.

## 8. Migration/rollout history (decided, now mostly landed)

- **M0** decisions + one-voter Raft prototype + `LogStore` reuse — landed.
- **M1** three-voter shadow ledger, gRPC transport, bootstrap/membership, shadow balances vs
  freeze/engine — landed and extended into live ledger.
- **M2** enforce freezes on Raft: intents/outbox, release on terminal events, quorum response,
  per-target flag/fail-closed, status/read/reconcile metrics — landed for spot/perp/options
  with their product ledgers.
- **M3** DB projection, clearing client, reconciliation/dashboards/backup, deposits/withdrawals/admin,
  HPA/PDB manifests — partly landed (dispatcher/ingestor/lease/HPA, backup/restore, reconcile,
  admin CLI, LedgerService renderer); clearing policy service and PostgreSQL projector follow-ups
  (`#38b–#38e`; #38a schema/migrations + batch/checkpoint done) remain open.
- **M4** Raft chaos/HA evidence — leader kill, partition, late join, snapshot, reversion, quorum
  loss, rolling restart and 3/5-voter profiles landed/exercised; DB failover drill remains `#39c`.
- **M5** margin/perpetual — delivered as the separate [`perp_ledger/`](../../perp_ledger/README.md),
  not in the spot ledger.
- **Rollback:** disable the enforcement flag/return to shadow mode; engine remains order authority
  with no engine data migration; on corruption stop new orders, restore journal/snapshot,
  reconcile, re-enable. The current per-target close-only gate and backup/restore drill implement
  the operational part.

## 9. Open questions / remaining follow-ups

Status as of 2026-12-16 (original 21 questions condensed):

- **Resolved/implemented:** cell scope (one Raft group per cell, v1 one cell), Raft voters 3/5,
  CL1 default plus CL2 client path, HPA contract for stateless tiers/leases, direct gRPC
  `StreamEvents` default with JSON fallback/archive resync, perpetual scope (separate perp ledger),
  async API `202` + status polling, standalone/recovery dispatcher with outbox/lease, outbox
  quarantine/retention policy (terminal cap 100k + operator actions; retention/backup policy still
  product-specific), clearing batch settlement and per-fill capability, Raft transport reuse (copy/
  adapt first; shared extraction remains a future refactor), Raft fsync `always` default and
  reversion-watch evidence, engine dedupe caveat mitigated by pinning/lookup/quarantine (durable
  time-based dedupe still open).
- **Still open:** PostgreSQL rebuild/reconciliation, lag metrics and failover (`#38b–#38e`,
  `#39c`; #38a schema/migrations and projector batch/checkpoint done), clearing policy service,
  asset registry, withdrawal/custody ownership and approvals (user management postponed), auth/user
  identity (`#1a` internal service auth / `#40a`; `#1b` user management postponed), fee/rebate
  policy (negative fees/rebate account), engine protection for market/stop-market spend beyond
  hold estimation (no `max_quote_spend`/`protection_price` gate in engine), DB retention/RPO/RTO
  and projection placement, build-vs-buy TigerBeetle/Formance spike if ownership of ledger
  correctness changes, `#43` RocksDB/LSM store and user-range cell implementation.
