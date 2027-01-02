# 💱 Spot service — asset ledger

> **Top-level service:** Spot · **Shared peers:** [Perpetual](../README.md#perpetual-service) ·
> [Delivery futures](../README.md#delivery-futures) ·
> [matching engine](../match_engine/README.md) · [market data](../market_data_system/README.md) ·
> [order entry](../order_system/README.md) · [trading terminal](../trading_terminal/README.md) ·
> [control plane](../k8s_control_plane/README.md)

The Spot service is the balance-owning side of the exchange. This crate (`matchengine-ledger`) is its
core Raft ledger: it owns balances, holds, order intents and settlement, and it is the authority the
spot order path writes before the matching engine sees an order. The perpetual, options and delivery
services have their own [`perp_ledger`](../perp_ledger/README.md),
[`options_ledger`](../options_ledger/README.md) and [`delivery_ledger`](../delivery_ledger/README.md);
all four are separate Raft groups with independent wire/snapshot versions, so they roll and fail
independently. The options ledger is not this spot schema (see the
[options survey](../docs/options/OPTIONS_SYSTEM_SURVEY.md) and
[live-contract billboard](../docs/CONTRACT_BILLBOARD.md)).

**Status:** implemented and lab-exercised end to end — order intents/outbox, coalesced `Submit`
batching, the claim/lease dispatcher as the sole engine writer, ordered engine-event ingestion and
settlement, three-voter failover, follower reads, per-target ingestor Lease/HPA, reconciliation,
the asynchronous PostgreSQL projector, the shared backup/restore drill, and the spot grid fill/admission controls (wire **v10**, snapshot **v14**).

## 🗺️ Spot service map

| Piece | What it does | Where |
|---|---|---|
| **Spot ledger** | Accounts/holds, deposits/withdrawals, order intents/outbox, settlement, snapshots | this README |
| **`dispatcher`** | Outbox recovery worker and sole engine writer; replicated claim/lease | this README |
| **`ingestor`** | Ordered engine-event consumer; applies fills/lifecycle and advances the cursor | this README |
| **`projector`** | Async PostgreSQL projection worker; transactional batches + checkpoint | this README · [`migrations/`](./migrations) |
| **Order entry BFF** | Ledger-only spot placement, cancel/amend, wallet, freeze estimates and events | [`order_system/`](../order_system/README.md) |
| **Matching engine** | Executes the spot order and reports exact fills/fees | [`match_engine/`](../match_engine/README.md) |
| **Market data / terminal** | Book, trades, history and the spot trading UI/wallet | [`market_data_system/`](../market_data_system/README.md) · [`trading_terminal/`](../trading_terminal/README.md) |
| **Control plane** | `LedgerService`, ingestor/dispatcher workers, probes and rollouts | [`k8s_control_plane/`](../k8s_control_plane/README.md) |

## 🔄 Spot order lifecycle

```text
BFF PlaceIntent ──► ledger Raft entry: reserve worst-case hold + order intent + submit outbox
      │ returns 202 with intent id/status URL
      ▼
dispatcher (sole engine writer; replicated claim/lease)
      └─ engine Batch: Place/Cancel/Amend
               └─ BindOrder / reject / expire
      ▼
ingestor: engine StreamEvents in (log_index, ordinal) order
      └─ ApplyEngineEvents / SettleBatch: release hold, debit/credit, maker/taker fees
```

The BFF returns `202` as soon as the reservation is durable; execution is a later, observable step.
A positive `--order-wait-ms` opts back into waiting for the bind. The engine records fees but does
not hold balances: the ledger freezes the trading asset before the engine write and settles exact
maker/taker fees from that freeze.

## 🏦 What it is

The matching engine is balance-agnostic: it matches orders and reports exact fills and fees but
holds no accounts, freezes or balances. `matchengine-ledger` is the separate authority that owns
them:

- an in-memory, double-entry ledger with `available`/`held` buckets, deposits, withdrawals,
  reserves, releases, transfers and order intents;
- a fixed 3/5-voter OpenRaft group per cell; the leader is the single writer and followers apply the
  same log;
- a durable Raft log plus state-machine snapshots; PostgreSQL is an asynchronous read-model
  projection with exact-decimal `NUMERIC(39,18)` rows and a checkpoint, never the order-path authority;
- a binary internal API (`Submit`, `SubmitBatch`, `GetAccount`, `GetOrder`, `GetOrders`, `GetOrderBySequence`, `GetCursor`,
  `GetTargetStatus`, `PendingOutbox`, `AwaitPending`, `WaitOrders`, `ClaimOutbox`) and a node binary.

## 📈 Scale-out

The v1 ledger is one Raft cell. The scale-out axis is a **product-scoped user-range cell**: one
Raft group per contiguous spot user range, paired with the order-system BFF shard for the same
range. A fill between cells is two idempotent postings, each consuming a pre-trade hold, with a
per-cell clearing account and a projector reconciliation. Do not shard the trading ledger by asset
or symbol. The design is shared with the perp ledger (same store/cell/migration contract, separate
Raft group and release train); implementation is deferred. See
[`docs/LEDGER_SCALE_DESIGN.md`](../docs/LEDGER_SCALE_DESIGN.md) and
[`docs/spot/IN_MEMORY_ASSET_MANAGEMENT.md`](../docs/spot/IN_MEMORY_ASSET_MANAGEMENT.md) §5.4.1 and §11.5
(the condensed design record; this README is the current implementation contract).

## 🧩 Where it fits

[![Order system, clearing and match engine — ledger integration](../docs/order-clearing-engine.png)](../docs/order-clearing-engine.html)

```text
order-system BFF ──► ledger PlaceIntent ──► outbox dispatcher ──► engine /write
                         │
clearing ───────────────► ledger SettleFill/SettleBatch ──► postings
                         │
                         └──► async PostgreSQL projection (projector)
```

The order system calls the ledger for `PlaceIntent`/cancel/amend and reads balances from it;
clearing submits idempotent settlement instructions. The order intent/outbox state machine, fills,
engine-event ingestion, batch settlement, Raft transport/API, snapshots, the claim/lease dispatcher,
per-target ingestor Lease/HPA, follower reads, reconciliation and the shared backup/restore drill are
implemented. The #38a PostgreSQL schema/migrations and projector batch+checkpoint are complete
(2026-12-31); the full rebuild/reconciliation/failover slices (#38b–#38e/#39c) remain open. The demo order desk
enables spot enforcement with `--ledger-addr`; without it, it keeps the labelled estimate-only path.

## 📝 Order intent lifecycle

`PlaceIntent` is one Raft entry: it validates the order shape, moves the worst-case freeze from
`available` to `held`, creates an `OrderIntent` and appends a `Submit` outbox record. A retry with
the same `(user, target, client_key)` and identical terms returns the original intent; a changed
payload is rejected with `duplicate_client_key`. The engine submission is an idempotent outbox saga:

1. the dispatcher claims a `PendingOutbox` page with a replicated short lease, calls the engine with
   the same client key and appends `BindOrder`/`BindOrders` (accepted), `BindAndFinish` (a no-fill
   terminal, recording the engine sequence and finishing in one entry) or `RejectOrder` (definite
   failure). With `--batch-max N` (default 1, off) it groups the claimed records by target and
   sends one engine `MatchEngineRequest::Batch` plus one `LedgerCommand::Batch` containing
   `BindOrders` and the per-record finish/reject commands, so one engine entry and one ledger entry
   cover the page; each record keeps its own sequence and outcome. A batch that the engine rejects
   as a whole falls back to the per-record path, and a failed `BindOrders` retries each bind
   individually. An application rejection is a `Rejected` event with `error` unset (FOK unfillable,
   post-only crossing, amend_would_cross); the dispatcher rejects the submit/amend instead of
   binding or confirming it, matching the inline BFF. Ledger-only entry dispatches immediately
   (`--grace-ms 0`, default); `--grace-ms` remains for a migration-era inline BFF. `run_once` checks
   the pending page before appending a replicated claim, so an idle worker does not write a Raft
   entry every poll. The dispatcher re-reads the order's outbox state before dispatching; completed
   outbox history is capped at 4,096. A Submit that falls `--quarantine-after-seqs` (default
   100,000) behind the applied head first looks up `submission:<intent-key>` on the engine; a
   retained record is bound to its original sequence without another write. A definite miss is
   quarantined: `QuarantineOutbox` marks it `quarantined` and the order `Unknown`, retaining the
   hold until an operator rebinds or cancels it. The engine pins submission records for live
   orders and keeps terminal records while their entry is still in the event window, so this
   resolves the common crash-between-write-and-bind case.
   An amend closes the engine-write outbox record with `AckAmendDispatch`; the
   engine's ordered `Amended` event confirms the pending terms and binds the new
   identity: a same-price volume reduction keeps the resting sequence, while a
   price move re-inserts under a new one. The amend request's own `sequence` is
   never an order identity. The dispatcher periodically scans non-terminal
   intents with a pending amend (`PendingAmends`); once the ledger event cursor
   has caught up to the engine's latest event, it reads the live engine order and
   either completes the amend with `ReconcileAmend` (applying the pending terms
   and binding the observed sequence) or, if the engine still shows the old
   terms, retries the amend with a fresh deterministic key. A terminal intent is
   never rebound by a recovered submission; a stale Submit whose bind sequence
   is held by a terminal ledger order takes the sequence over, while a conflict
   with a live order is quarantined once with an explicit reason instead of
   looping. Stale Submit recovery also cancels the recovered engine order when
   the intent is already terminal;
2. `CancelIntent`/`AmendIntent` append their own outbox records; a cancel never releases the hold
   until the engine confirms a terminal event, and an amend reserves an increase before dispatch;
3. `SettleFill` settles both order sides and fees in one entry, consumes the holds, advances
   `filled_volume`, releases a buy's price improvement when the order fills, and dedupes by
   `(engine_id, log_index, ordinal)` with a payload hash. A fill that exceeds its pre-trade hold
   funds the shortfall from the owner's `available` balance first; only an insufficient available
   balance is rejected (`insufficient_hold`). This keeps a market fill above its protection price
   settling instead of stalling ingestion, and leaves an unfunded fill blocked for manual repair;
4. unknown engine outcomes keep the hold; `ConfirmAmend`/`RejectAmend` release or apply the
   reserved delta only after the outcome is known.

A fill that arrives while an amend is pending applies against the old terms and
volume. When the ordered `Amended` event lands, `ConfirmAmend` adds the new open
volume to the updated filled volume and reconciles the hold to the amended
target (including a top-up after a pre-amend fill consumed part of the old
hold). A `CancelIntent` supersedes an unconfirmed pending amend: an amend that
the dispatcher never claimed is rejected and its reserved delta released; an
amend that is acknowledged or claimed is left pending, and the dispatcher
resolves the live engine order matching either the old or pending terms,
reconciles a moved sequence when the event cursor is caught up, and cancels it
instead of deferring forever. The ordered `Cancelled` event clears both the
cancel and amend flags and releases the hold.

## 📥 Engine event ingestion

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
  `cargo run --bin ingestor` is the reference stateless clearing/settlement worker: it talks gRPC to
  both the engine event stream and the ledger, and is safe to place behind a per-target lease.
  It opens a one-page `StreamEvents` stream per page by default (re-anchoring each time);
  `--persistent-event-stream true` keeps one long-lived stream for high event rates.
- **Blocked, not skipped.** An unknown fill sequence, an overflowed notional/fee, an unfunded
  hold (the owner has no available balance for the shortfall), or a cursor older than the retained
  engine window stops the page and is retried. The cursor does not advance, so the fill cannot be
  lost. An unknown sequence (or a legacy `amend_pending` response) gets a short (5 s) retry grace
  first: the dispatcher/BFF binds in a separate ledger entry just after the engine write, so the
  ingestor can observe the fill first; a normal bind race retries successfully instead of closing
  the symbol. The first retry backs off 10 ms (exponential thereafter), so the normal race does
  not add a 100 ms tail. The dispatcher commits each coalesced engine Batch chunk's binds before
  sending the next chunk, so a large claimed page cannot leave early fills unbound while later
  engine writes run. Any fatal page error that remains after that grace (unknown fill still
  unbound, expired cursor, overflow, invalid event, or an unexpected ledger response) writes the
  replicated close-only gate for that target, so new places/amends fail with `target_closed` while
  cancels continue; `ledger-cli open-target` reopens it only after reconciliation. A
  reconciler/dispatcher must bind the missing order, fund the account, or repair the target before
  the stream resumes. A late bind does not auto-clear the gate: a page that eventually applies
  keeps `close_only` true until the operator opens the target, and the gate, cursor and settled
  fills survive Lease handoff and snapshot/restart.
- **Race diagnosis, logging and metrics.** A fill is visible in the engine event log before the
  dispatcher's separate ledger `BindOrder` entry commits, so a healthy high-rate stream briefly
  sees `Rejected(UnknownSequence)` and retries inside the grace; the earlier multi-second
  close-only incident was a fill racing a pending amend whose gate stayed latched after the late
  confirmation. Dispatcher amend success now only acknowledges dispatch and the ordered `Amended`
  event confirms the terms, so normal fill/amend races do not close the target. Repeated
  `ledger ingest stalled` warnings are deduplicated per error class and emitted at most once per
  `--stall-log-interval-ms` (env `INGESTOR_STALL_LOG_INTERVAL_MS`, default 30 s), carrying the
  suppressed count, cursor/engine-tail/lag, attempts, grace remaining and close-only state; short
  recovered races are metric-only. `IngestStats` tracks per-page/applied/skipped/failure counters,
  `UnknownSequence`/`AmendPending` retries and grace expirations, close-only publishes/failures
  and active latch, warning/suppression/recovery counts, standby polls, cursor lag in engine log
  entries (`tail.log_index - cursor.log_index`) and `has_more`. `ingestor --status-addr` serves
  `/health`, `/ready` and Prometheus `/metrics` (`ledger_ingest_*`: pages/events/applied/skipped/
  failures, retries, grace expirations, close-only, stalled/stall ms/grace remaining, stall
  warnings/suppressed/recoveries, standby polls, cursor/tail/lag/has_more and lease held).
- **Amend ordering.** `ConfirmAmend` is idempotent, and an `Amended` event confirms a pending
  amend only when its price/volume match. The dispatcher's amend response only appends
  `AckAmendDispatch` (closing the outbox record without repricing or rebinding), so the ingestor
  processes any earlier fill on the old sequence against the old terms and then confirms and binds
  the new sequence from the ordered `Amended` event. If an amend was already confirmed (for example
  by an operator/direct command), the ingestor treats the event as already applied and still binds
  an engine identity change. Rapid successive amends therefore advance the cursor without
  `amend_mismatch`, a retry loop or a close-only gate.
- **Idempotent.** Replaying a page after a crash is a no-op for every already-applied event; the
  ledger returns `applied`/`skipped` counters and the cursor. Fill dedupe is scoped by target:
  `FillKey` is `(target, engine_id, log_index, ordinal)`, so independent spot targets that share
  an engine id (the quickstart configures every spot target with `engineId: 0`) never collide in
  `seen_fills`. Replaying the same target/event with the same payload is idempotent; a conflicting
  payload is rejected as `duplicate_event`. Snapshot v12 scopes `seen_fills` by target; loading a
  v11 snapshot drops its unscoped legacy entries (the replicated engine cursors still guard normal
  stream replay).
- **Atomic batches.** `ApplyEngineEvents` and `SettleBatch` apply in place with a journal of the
  touched accounts, holds, orders, outbox records/leases, sequence bindings, terminal keys and
  seen fills. A later failure rolls the journal back; terminal/outbox pruning waits for commit,
  so rollback never has to reconstruct arbitrary pruned history.
- **Lifecycle vs fills.** A `Rested`, `Triggered`, `Rejected`, `Cancelled`, `Expired` or `Amended`
  event for an order the ledger has not bound is ignored because it carries no ledger postings (the
  dispatcher/outbox owns a matching intent). A fill for an unknown sequence still blocks; it is
  never silently applied.

## ✅ Ledger capabilities

- `LedgerTypeConfig` for OpenRaft 0.10.
- Fixed-width command/response fields; the command enum is `Clone` rather than `Copy` because
  `SettleBatch` and `ApplyEngineEvents` carry one `Vec` for an atomic batch.
- In-place atomic batch apply: touched accounts, holds, orders, outbox records/leases, sequence
  bindings, terminal keys and seen fills are journaled and rolled back on failure; terminal/outbox
  pruning is deferred to commit. `cargo bench --bench apply_batch` reports the large-state path
  (445k orders: one fill ~0.8 ms, 12-15 allocations, ~6-7 KiB).
- Double-entry `LedgerState`: deposits, withdrawals, reserves, releases, transfers and order
  intents with holds and an in-ledger outbox.
- `FxHashMap` hot apply; canonical sorted snapshot/state-hash representation.
- Persistent `LedgerStateMachine` snapshots with magic/version/CRC.
- Direct reuse of `matchengine_raft::store::LogStore<LedgerTypeConfig>`.
- One-node Raft harness with restart/snapshot recovery tests.
- Versioned postcard wire codec and `wire` benchmark.
- Internal gRPC ledger API (`Submit`, `SubmitBatch`, `GetAccount`, `GetOrder`, `GetOrders`, `GetOrderBySequence`, `GetCursor`,
  `GetTargetStatus`, `PendingOutbox`, `AwaitPending`, `WaitOrders`, `PendingAmends`, `ClaimOutbox`) using `bytes`/postcard payloads.
  `WaitOrders` blocks on the applied-sequence watch for per-order submit/cancel/amend predicates
  with the caller's read-your-writes barrier, capped per item at 5 s; it is additive and older
  peers return `Unimplemented`. `PendingAmends` is the additive read that lists dispatched amends
  still awaiting ordered-event confirmation for dispatcher reconciliation.
  `GetTargetStatus` is a local read of the replicated close-only gate; the order-system BFF uses it
  to project `close_only`/`unavailable` into its phase surfaces instead of advertising `trading`
  while new places are rejected. `ProjectionFeed` is the additive committed-projection tape:
  applied commands carry their row deltas. When a checkpoint is outside the bounded in-memory
  journal, the feed reports the window bounds and returns no entries; the client reassembles a
  consistent encoded snapshot through the separate `ProjectionSnapshot` RPC in resumable 4 MiB
  sequence/offset chunks.
- gRPC Raft transport: bidirectional `AppendStream` with role-specific replication/heartbeat/snapshot
  channels, unary AppendEntries/Vote/PreVote, chunked InstallSnapshot and a bounded server drain on
  shutdown.
- Three-voter cluster test with leader kill and post-failover writes, including a
  place/fill/cancel intent lifecycle that spans the failover.
- Forced-snapshot + purged-log learner test proving chunked snapshot install.
- Node binary with Raft/API servers, optional CL1 engine ingestion and `--init`/`--members`
  bootstrap. `--init` is idempotent: a restarted node keeps its durable membership instead of
  failing on an already-initialized cluster. A follower's leader redirect derives the leader API
  port as `raft_port - --api-port-offset`; the offset defaults to the local
  `raft_addr.port() - api_addr.port()` (1 for Kubernetes Raft 7101/API 7100, 100 for same-host Raft
  7200/API 7100). Pass the flag explicitly when the voters share a different offset; `0` keeps the
  uniform API-port fallback. The console derives the leader status port as
  `raft_port + --status-port-offset`, defaulting to the local status/Raft port difference (1
  Kubernetes, 100 same-host).
- `ingestor` binary for a standalone gRPC/HTTP settlement worker. `--start-at-tail` seeds a fresh
  ledger's cursor at the engine's current event tail, so a new ledger can join an engine that
  already has history instead of replaying orders it never reserved. The tail is read over the
  selected transport (`EventsStatus` over gRPC by default), so the gRPC worker never needs the
  engine's HTTP port. The initial status read retries with 100 ms → 2 s exponential backoff for
  `--events-status-timeout-ms` (default 10000), covering an election or a rolling Service; page
  fetches separately reconnect on `failed_precondition`/`unavailable`. A current engine can serve
  `StreamEvents` from a follower (leader linearizer anchor plus local pages), so the worker may
  point at a follower; if an older node returns `failed_precondition`, the worker asks `NodeStatus`
  for the new leader and reconnects before retrying the page.
- `dispatcher` binary for crash recovery: committed intents carry the complete engine order payload,
  and a claimed page is read with one `GetOrders` RPC (1..=256 ids, one state lock). Engine batch
  writes for different targets run concurrently up to `--target-concurrency` (default 8), while
  chunks for the same target stay ordered. The
  and the worker claims `PendingOutbox` pages with a replicated short lease before draining them
  through the gRPC `MatchEngineApi` with deterministic `intent:<order_id>`, `cancel:<order_id>` and
  `amend:<order_id>` ids. The lease is persisted in snapshot v7, so a leader change cannot hand the
  same record to another replica until expiry; the deterministic ids keep a retry idempotent.
  `--worker-id` overrides the hostname/pid default, `--lease-ms` sets the lease duration,
  `--await-pending-ms` (default 1000; 0 disables) waits on the ledger's applied-sequence watch for a
  claimable page; an older ledger without `AwaitPending`, or a failed wait, falls back to the
  `--poll-ms` idle sleep,
  `--quarantine-after-seqs` sets the stale-outbox threshold (0 disables it) and
  `--retention-interval-ms` (default 5 s; 0 disables) closes a target whose ledger cursor is older
  than the engine's retained event window even if the ingestor is stopped.
- `ledger-cli` for boundary administration: `deposit`, `seed` (top up a user range to a target
  balance per asset), `account`, `cursor`, `close-target`, `open-target` and `resync`.
  `resync --archive <events_bridge.jsonl> --target <t> --engine-id <e>` replays the durable
  archive from the replicated cursor (or `--after log_index:ordinal`), skips duplicate lines and
  validates every event through the live-ingestor conversion. Use `--dry-run` first; the target
  remains close-only until an operator opens it after reconciliation.
- `ledger-cli reconcile --target <t> --engine <http-addr> --engine-id <e>` compares the
  engine's `orderbook_orders`/`orderbook_stops` with the ledger's non-terminal intents and
  holds. It reports orphan engine orders/stops, stale intents, term/owner differences and
  hold mismatches, prints a deterministic JSON `ReconcileReport`, and exits `1` when the book
  is not clean. The data comes from the new read-only `ListOrders` RPC (a compact
  `ReconcileOrder` projection; the wire envelope is unchanged) and the engine gRPC `Read` RPC
  at `--engine` HTTP port + 1000, so it also works from a ledger pod whose NetworkPolicy admits
  engine gRPC but not engine HTTP.
- Leader-aware `LedgerClient`: writes follow a follower's `ForwardToLeader` hint, re-dial the
  leader's API address and cache it. The API server maps the leader's Raft address to its API port
  with the `--api-port-offset` rule (defaulting to the local Raft/API difference), so a multi-voter
  API Service works without a leader-only selector and a same-host per-node layout follows the
  leader's own port. Reads can use `LedgerReadMode::PreferFollower`: they go to the configured
  endpoint (a multi-voter Service spreads them), carry the client's high-water `seq` as a `min_seq`
  barrier, and follow one leader hint only when the serving voter is behind. The BFF opts into this
  mode; the default remains leader-first for compatibility. Order status and engine-sequence
  resolution use the
  `*_leader` variants so a lagging voter cannot report a just-bound intent as missing.
- `LedgerService` CRD in the control plane: the operator renders the three-voter StatefulSet,
  one PVC per voter, PDB `minAvailable: 2`, preferred anti-affinity/topology spread, NetworkPolicy,
  API/headless Services, one ingestor per `spec.targets` entry and one dispatcher, and rolls stale
  voters one at a time. `k8s_control_plane/deploy/ledger-service.yaml` is the lab CR.
  `ledger-ha.yaml` remains a static bootstrap/fallback; `ledger-ha5.yaml` is the five-voter
  two-failure profile (`minAvailable: 3`). `spec.replicas` is the voter count (default 3, odd 1-9);
  scaling the StatefulSet is not a Raft membership change, so use
  `ledger-cli add-learner`/`change-membership` for that. See
  [`docs/VOTER_SIZING.md`](../docs/VOTER_SIZING.md). An optional `--status-addr` listener serves
  `/health`, `/ready` and `/metrics` for kubelet probes and scrapes without a sidecar.
- Ledger endpoints accept `host:port` or an `http://` URI, so a Kubernetes Service DNS name works for
  the BFF, the ingestor and the dispatcher.
- Sequence index, replicated engine cursor, `ApplyEngineEvents`, `SettleBatch` and
  `SettleFill`; maker/taker fees post to the fee account.

Order lifecycle commands: `PlaceIntent`, `CancelIntent`, `AmendIntent`, `BindOrder`, `RejectOrder`,
`CancelOrder`, `ExpireOrder`, `ConfirmAmend`, `RejectAmend`, `AckAmendDispatch`, `ReconcileAmend`,
`SettleFill`, `SettleBatch`, `ApplyEngineEvents`, `QuarantineOutbox`, `SetTargetStatus`,
`ClaimOutbox` and `Batch`. `ReconcileAmend` is appended last so existing postcard command indices
stay stable.

The dispatcher lease is a replicated `ClaimOutbox` write persisted in snapshot v7. It prevents a
leader change or worker restart from handing the same record to another replica before expiry;
engine client-order ids and ledger idempotency remain the final barrier if a worker crashes
mid-call.

Terminal-order retention is bounded: the ledger keeps at most 100,000 terminal orders, prunes the
oldest in 1,000-order slack batches, and drops their client-key, engine-sequence and outbox
bindings. A persisted `terminal_watermark` records the highest pruned `updated_seq`; `/metrics`
exposes `ledger_terminal_orders` and `ledger_terminal_watermark`. A retry inside the retained window
still returns the terminal intent; a retry after it can create a new intent, matching the finite
engine client-order-id window. A v6 snapshot with more than 100,000 terminal orders is
pruned during load, so the v7 migration also bounds an existing oversized cell.

Quarantined unbound submits can be bulk-rejected without a cell wipe. After confirming the engine has no order
for the intent, the leader console accepts:

```sh
curl -sS -X POST http://<ledger-status>/console/api/ledger/prune-quarantined \
  -H 'Content-Type: application/json' -H 'X-Console-Action: 1' \
  -d '{"engineAbsent":true,"maxOrders":10000}'
```

It rejects up to `maxOrders` (1..=10,000) `Unknown` orders whose Submit outbox is `Quarantined`
and has no engine sequence, in batches of 128 `RejectOrder` commands. Each rejection releases the
hold and marks the order `rejected`; the terminal retention cap then prunes it. The response carries
`rejected`, `remainingUnbound`, `remainingBound` and `terminalOrders`, so a script can loop until
`remainingUnbound` is 0. Bound Submit/Cancel/Amend quarantines still need per-order
`rebind`/`cancel-intent` reconciliation, because the engine may hold the order. `/metrics` exposes
`ledger_outbox_quarantined_unbound` and `ledger_outbox_quarantined_bound`. The action uses existing
`RejectOrder` commands, so the wire envelope and snapshot version do not change.

Not implemented yet: a separate clearing policy service, PostgreSQL journal rebuild/reconciliation,
lag metrics and DR drills (#38b–#38e/#39c), and an asset registry. The `min_seq` read barrier,
membership/bootstrap RPCs, `TransferLeader`, the status listener and the 3/5-voter profiles; the
Raft `read_index`/lease read policy remains a throughput optimization.

<a name="run"></a>
## 🚀 Run

For the complete laptop spot+perp exchange (engines, both ledgers, BFF, market data, terminal and
simulators), see
[docs/RUNBOOK.md](../docs/RUNBOOK.md#spot-perpetual-and-options-simulators).

From this directory:

```shell
cargo test
cargo bench --bench wire
cargo bench --bench apply_batch -- --check
cargo bench --features bench-support --bench accounts
cargo bench --features bench-support --bench grpc_accounts
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings

# One-node dev ledger:
cargo run --bin ledger -- --id 1 --init \
  --api-addr 127.0.0.1:27000 --raft-addr 127.0.0.1:27001 \
  --data-dir /tmp/matchengine-ledger

# Same-host 3-node bare metal with per-node ports:
#   API 7100/7101/7102, Raft 7200/7201/7202, status 7300/7301/7302
# The binary defaults the offsets to the local port differences (100 here,
# 1 for Kubernetes Raft 7101/API 7100/status 7102). Pass them explicitly only
# when the voters share a different rule; 0 keeps the uniform API-port fallback.

# Standalone clearing/settlement worker (gRPC by default):
cargo run --bin ingestor -- \
  --ledger-addr 127.0.0.1:27000 \
  --engine-addr 127.0.0.1:21001 --engine-id 1 --target 1

# Kubernetes: one Lease per target (<name>-<target>) with an HPA-managed
# Deployment. Omit --lease-name for single-worker mode.
cargo run --bin ingestor -- \
  --ledger-addr 127.0.0.1:27000 \
  --engine-addr 127.0.0.1:21001 --engine-id 1 --target 1 \
  --lease-name ledger-ha-ingestor --lease-ttl-secs 15 --lease-renew-ms 5000

# Crash-recovery dispatcher (one mapping per ledger target; use the same
# ledgerTarget that the BFF sends in PlaceIntent). `--batch-max 128` coalesces
# a claimed page into one engine Batch and one ledger Batch:
cargo run --bin dispatcher -- \
  --ledger-addr 127.0.0.1:27000 \
  --engine 1=127.0.0.1:21001=1 --batch-max 128 --target-concurrency 8

# Boundary administration. Asset codes are hashed to a stable id; `seed`
# tops a user range up to the given balance and is safe to re-run.
cargo run --bin ledger-cli -- --addr 127.0.0.1:27000 \
  seed --users 0-999 --fund BTC=10 --fund USDT=1000000
cargo run --bin ledger-cli -- --addr 127.0.0.1:27000 \
  account --user 0 --asset BTC
```

`ledger-cli seed` reads each account first and only deposits the shortfall, so a re-run after a
partial seed converges instead of double-crediting. The external reference is derived from
`(user, asset, target, current)`, which also makes a retried deposit idempotent.

The crash/eviction acceptance matrix (submission/event eviction, ledger restart during
close-only/quarantine, dispatcher crash between engine write and bind, and archive resync) is in
[`docs/spot/LEDGER_RECOVERY_MATRIX.md`](../docs/spot/LEDGER_RECOVERY_MATRIX.md).

## 🧮 Grid fill and admission compatibility (wire v10 / snapshot v14)

Wire **v10** and snapshot **v14** complete the spot grid MVP path: fills settle on the
strategy account owner, replenish the adjacent opposite child (with lot/fee rounding,
post-only-dormant levels, durable `pending_action` + fence on rejection, and partial-fill
slices), and expose replicated admission controls (fingerprint/trigger/TP-SL buckets,
per-user/per-symbol child budgets, traffic-class claim reservation and the entry kill switch).
`GridDecisionCandidates`, `ListGridTransfers` and `ApplyGridObservationWithEvidence` add the
stateless `grid-observer` and strategy transfer-history contracts. Snapshot v14
keeps transfer idempotency receipts independent of the bounded audit ring and
prunes empty terminal grids under a per-user retention cap. Fill apply derives
per-level working-child counts in one pass, observer candidates use an ordered
range scan, and the observer submits decisions in bounded Raft batches. Snapshot v12 records
load with new grid fields defaulted; all spot
ledger voters and coupled workers (`order-system`, `dispatcher`/router, `projector`) must be
upgraded together because the wire envelope is v10. Wire v9/snapshot v12 remain the historical
fill-key release below.

`UpdateGridRisk` is appended at the end of `LedgerCommand` for the #69d TP/SL/range editor; it
does **not** change spot wire **v10** or snapshot **v14**. For `take_profit` and `stop_loss`,
`Option<Option<i128>>` distinguishes omitted (`None`), clear (`Some(None)`) and set
(`Some(Some(raw))`); `range_action` uses the same shape with code `0` = pause and `1` = close.
The command requires the owning user, the exact `expected_revision` and live status `armed` or
`active`. It rejects an empty update, non-positive or non-tick TP/SL, a TP/SL on the wrong side of
the reference or armed trigger price, an unknown range action and concentration-cap violations
(recomputed fingerprint and changed TP/SL buckets, excluding the strategy itself). An unchanged
risk edit is an idempotent no-op returning the current revision. Because postcard command indices
are append-only, an older voter cannot decode this new variant: upgrade **every spot voter** and
the coupled dispatcher/router/projector workers before starting BFF replicas or terminal builds
that use `PATCH /api/v1/grids/{strategy_id}`. Existing wire-v10/snapshot-v14 readers do not gain a
new schema version; the release is additive at the end of the command enum.

`ReconcileGridChildren` is appended after `UpdateGridRisk` for deterministic repair of legacy
child-order bookkeeping; it also leaves spot wire **v10** and snapshot **v14** unchanged. It
rebuilds the working-child count from the retained non-terminal child intents and raises
`cancelled_qty` to the sum of unfilled volume on retained terminal cancelled/expired/rejected
children (a floor; already-accounted and pruned history is preserved). It advances the
deterministic child-slice allocator beyond every retained child intent of the strategy, so a
snapshot that persisted `next_slice = 1` while all children also used slice 1 can place a fresh
ladder instead of treating each deterministic id as a duplicate. The same scan runs before
ordinary placement and replenishment, preventing future child-id collisions. An active grid is
fenced to pause with a `child_missing` pending action when its working children are below the
recorded count or below `grid_count` minus dormant levels; its remaining children are cancelled.
The total is intentional: after a fill, replacement can move to an adjacent level so a
particular level can legitimately have no child. It also drops legacy dormant marks for levels
whose retained rejected children were all managed pre-submit cancellations (identified by a
retained cancel outbox) or old wrong-symbol child rejections, while preserving genuine post-only
rejections. Managed cancellations and wrong-symbol rejections no longer mark a level dormant. An
already-stopping grid completes its pause/stop/close drain when possible. A `close` drain places
one market sell order in the separate close-order namespace for the full lot-rounded strategy
base inventory, refuses to count that order as a ladder child, sweeps sub-lot dust back to the
parent and only completes the grid once the strategy base account is flat; reconciliation retries
that single close order when an old binary left a `close` fence stuck with no live close order.
Once a grid is paused with no live children, the command acknowledges and clears its
child-missing pending action/halt so the ordinary `ResumeGrid` path can place a fresh ladder;
the command itself never places ladder orders and does not reconstruct historical fills or PnL.
It is idempotent. As with any appended command, upgrade every spot voter before starting BFF
replicas or other producers that call `POST /api/v1/grids/{strategy_id}/reconcile`.

## ↔️ Fill-key compatibility (wire v9 / snapshot v12)

`FillKey` is `(target, engine_id, log_index, ordinal)`. The v8 wire payload and
v11 snapshot encoded only `(engine_id, log_index, ordinal)`, which collided when
multiple spot targets shared one engine id (`engineId: 0` in the quickstart).
Wire **v9** and snapshot **v12** are a coupled breaking change: `SettleFill` and
`SettleBatch` payloads change shape and v11 snapshots cannot distinguish which
target owned an unscoped `seen_fills` entry, so a v11 snapshot drops those
entries on load while preserving orders, balances, outbox and engine cursors.
Rebuild and roll the spot ledger voters together with every client of the spot
ledger wire (`order-system` BFF, `perp`/`options`/`delivery` bridges,
`ingestor`/spot router and `projector` workers); do not leave a v8 client
talking to a v9 voter. The quickstart manifest declared wire **v9** / snapshot
**v12** for both spot ledger shards at that release; the current manifest declares
wire **v10** / snapshot **v14** for the grid release above.

## 🗄️ PostgreSQL projection

`ledger/migrations/0001_initial.sql` defines the #38a read model: `ledger_journal`,
`ledger_entries`, `account_balances`, `holds`, `ledger_orders`, `order_intents`,
`dispatch_outbox`, `projector_checkpoint`, downstream `outbox` and `reconciliation_breaks`.
`ledger/migrations/0002_history.sql` adds append-only `spot_order_history` and `spot_fills`
tables for the BFF order/trade history routes (`PROJECTION_DATABASE_URL`). All amounts use exact
`NUMERIC(39,18)` and decimal strings; u128 ids use `NUMERIC(39,0)`.

The ledger state machine records one projection entry per applied sequence with its row delta
(upserts and tombstones). A placement batch is all-or-nothing: if any sub-command is rejected,
the rollback rewrites the entries emitted by that batch to carry the restored post-rollback row
values, so the projector never writes phantom orders, holds or outbox rows. `projector` (built
from this crate) tails `ProjectionFeed` after the checkpoint and writes the journal rows, all
deltas and the new checkpoint in one transaction. Feed pages are accumulated into a bounded
commit batch (`--commit-max-entries` 1024, `--commit-max-bytes` 4 MiB,
`--commit-max-age-ms` 1000) so the small pages observed under light load do not each pay a
commit. Within a batch, repeated row keys collapse to their final value and sequence; each table
lane is written with one `jsonb_populate_recordset` statement per 500-row chunk, while journal,
entry and fill rows use multi-row inserts. The per-key `spot_fills_user_order_idx` migration also
bounds `myTrades?orderId=` lookups to one engine order sequence. Deterministic paths such as grid
child orders can record timestamp 0; `0004_backfill_zero_timestamps.sql` backfills existing order
and fill history from the journal's commit time, and the projector uses projection time as the
fallback for future zero-timestamp rows (preserving the first nonzero timestamp on upsert).
Feed pages are entry- and byte-bounded
(32 MiB soft budget, one oversized entry still makes progress) so a legal page stays under the
64 MiB ledger gRPC message limit. Transactions take a per-stream advisory lock and re-read the
checkpoint, so retries, duplicate feed pages and concurrent replicas cannot project a committed
batch twice; journal idempotency is keyed by `(stream, ledger_seq, entry_no)` and a conflicting
payload for an already-journaled sequence is rejected without advancing the checkpoint.

If a projector starts behind the ledger's bounded in-memory journal (or after a ledger restart),
it fetches the cached encoded snapshot through resumable 4 MiB chunks and replaces that stream's
current-state tables
(`account_balances`, `holds`, `ledger_orders`, `order_intents`, `dispatch_outbox`) in one
transaction with the checkpoint. `spot_order_history` and `spot_fills` are history tables: a
snapshot resync merges its retained orders without deleting historical rows, and retention
tombstones delete only the current-state `ledger_orders` row. `ledger_journal` and `ledger_entries`
remain the append-only record of entries the projector actually received; a snapshot resync does
not backfill skipped sequences, so those tables (and pre-existing history) can have a gap up to
the snapshot sequence until the #38b journal rebuild slice lands.

`ledger/tests/projector_postgres.rs` exercises the schema and transaction path against a live
PostgreSQL when `PROJECTOR_TEST_POSTGRES_URL` is set (no-op otherwise), including rollback
atomicity, replay conflict, snapshot resync and exact decimals. The history read integration test
in `order_system` uses the same environment variable.

```shell
# Apply migrations and print the checkpoint.
cargo run --bin projector -- \
  --ledger-addr 127.0.0.1:27000 \
  --database-url postgres://matchengine:matchengine@127.0.0.1:5432/matchengine_projection \
  --stream quick-spot-ledger --migrate-only

# Run the continuous projector (--once projects one feed page and exits).
cargo run --bin projector -- \
  --ledger-addr 127.0.0.1:27000 \
  --database-url postgres://matchengine:matchengine@127.0.0.1:5432/matchengine_projection \
  --stream quick-spot-ledger
```

The quickstart overlay deploys a lab PostgreSQL and one projector per spot ledger shard plus per
perp ledger shard (`deploy/quickstart/postgres.yaml`; perp uses its own `perp_*` tables and
`perp-projector`). Rebuild from the journal, lag/health metrics, engine/custody reconciliation,
backup/restore and DB-failover drills remain TODO #38b–#38e/#39c.

## 💾 Scaling and durable storage

The current state machine is in-memory and snapshots the full state. That is suitable for the demo
and single-cell lab but not for millions of accounts or hundreds of assets. The shared spot/perp
decision is in [`docs/LEDGER_SCALE_DESIGN.md`](../docs/LEDGER_SCALE_DESIGN.md): local RocksDB/LSM
`LedgerStore` under the existing Raft, product-scoped user-range cells, clearing-account postings
and shadow-cell migration. [`docs/LEDGER_SCALING.md`](../docs/LEDGER_SCALING.md) remains the
detailed TiKV comparison and option analysis; tracked as TODO #43.

## 🔐 Account owners and the external boundary

The ledger is double-entry: for every asset, the sum of all account rows is zero. An
`AccountOwner` is one side of that chart:

| Owner | Meaning |
|---|---|
| `user:<id>` | A trading user's available or held bucket |
| `external` | The outside-world boundary for deposits and withdrawals (not a user) |
| `fee` | Accumulated maker/taker fees |
| `suspense` | Reserved for manual reconciliation; currently unused |

A deposit posts the amount to the user and the negative to `external`; a withdrawal reverses it.
A negative external balance is therefore the normal offset to user deposits, not missing money.
Orders, fills, transfers and holds never touch `external`; they move value between users, held
buckets and the fee account. The state machine validates that each asset sums to zero and that no
user available/held bucket is negative. The console hides `external`/`fee`/`suspense` rows by
default and exposes them through the **Internal accounts** toggle.

## 🧠 Memory sizing and startup replay

The ledger is in-memory: it decodes the latest snapshot, then replays the retained WAL tail at
startup. A 512 MiB voter limit is enough for a small demo but OOMs once the log and intent/outbox
maps grow past roughly a hundred thousand commands, especially while snapshotting. The lab and the
renderer default are 1 GiB request / 4 GiB limit. Keep enough headroom for the largest state
plus one snapshot build, and lower `--snapshot-logs` if a cell has long-lived high write load. The
lab's `ledger-ha` cell exhausted a 512 MiB limit under sustained order-entry load, so size voters
from the replay and snapshot budget rather than the steady-state maps. See the runbook for the
recovery procedure (reset the cell if the log cannot be replayed within the memory budget).

Include cumulative unique fills in the snapshot budget. Pruning terminal orders
keeps their fill deduplication records so replay cannot settle them twice.
Snapshot capture takes a copy-on-write reference to the ledger under the state
lock, then sorts and encodes it on a blocking task. An apply that overlaps an
in-flight snapshot pays the copy-on-write expansion for the state it touches,
so budget one additional state image; sorting and encoding require additional
memory even when the live order count is flat.

The node binary fsyncs the WAL on every append by default (`--wal-sync true`).
`--wal-fsync-ms N` (rendered from `LedgerService.spec.walFsyncMs`) keeps the
writes but fsyncs the active segment every N ms on a background task: placement
does not wait for a disk flush and the crash window is bounded to N ms.
`--wal-sync false` disables fsync entirely and is only for a deliberately
non-durable lab run. Removing `walFsyncMs` restores the durable default; the lab
runs the durable default, and the server-side submit coalescer (wire 6 `Batch`)
amortises one fsync over every command that queued while a write was in flight,
plus up to eight 128-command entries per `client_write_many` call
(`LEDGER_SUBMIT_ENTRIES_PER_WRITE`, default 8). Benchmarks are in
[`docs/ORDER_SYSTEM_BENCH.md`](../docs/ORDER_SYSTEM_BENCH.md).

## ☸️ Kubernetes lab deployment

`k8s_control_plane/deploy/ledger-service.yaml` is the OrbStack lab `LedgerService`:
three `ledger-ha` voters (API 7100, Raft 7101, status 7102, one `local-path` PVC per voter), one
ingestor per target (`ledger-ha-ingestor-11` btcusdt, `-12` eurusd, `-13` gbpusd, `-14` eurgbp,
`-15` nzdusd, `-16` eurchf) with `--start-at-tail`, and one `ledger-ha-dispatcher`. A target may
address a packed or supervisor shard; the ingestor follows the current leader for `StreamEvents`
and the dispatcher follows `ForwardToLeader` on writes. The base policy has no broad node CIDR; the
OrbStack lab also applies `ledger-ha-lab.yaml`.

### Per-target ingestor Lease and HPA

Each ingestor Deployment has a `coordination.k8s.io/v1` Lease named
`<ledger-cell>-ingestor-<target>` (for example `ledger-ha-ingestor-13`). The operator renders a
per-cell `ServiceAccount`, `Role` and `RoleBinding` with `get/create/update/patch` on `leases`;
the pod mounts that token. `--lease-name` enables the guard and `--lease-identity` defaults to the
pod name (`HOSTNAME`). Only the holder reads engine pages and advances the ledger cursor; a
standby replica waits for the Lease to expire or be released, then acquires it. The guard is
advisory: the ledger cursor is committed in the same Raft entry as the postings, so a brief
overlap is idempotent.

The renderer adds one HPA per target Deployment (`<deployment>-hpa`) with `minReplicas: 1`,
`maxReplicas` from `workers.ingestorMaxReplicas` (default 3) and CPU utilization
`workers.ingestorCpuPercent` (default 70). The HPA does not reset on the operator's reconcile
because ingestor Deployments omit `spec.replicas`; the HPA owns the scale. Each ingestor also
receives `--status-addr 0.0.0.0:<apiPort+3>` (7103 in the lab), Prometheus scrape annotations on
that port, `/health`/`/ready` probes and an observability NetworkPolicy ingress rule, so the
`match-ledger` Prometheus job scrapes both voters (7102) and ingestor workers (7103). Set
`ingestorMaxReplicas: 1` to disable standby replicas, or omit `--lease-name` outside Kubernetes
for the original single-worker mode.

The dispatcher Deployment renders `--batch-max` from `workers.dispatcherBatchMax`
(default 1, the per-record path; up to 128). At 128 a claimed page is one engine
`Batch` plus one ledger `Batch`, instead of one engine write and one bind entry per
intent.

The manager exposes `/api/v1/ledger-services` (list/create, detail,
manifests, scale, upgrade, image inventory) and the GUI **ledger** view. The static
`ledger-ha.yaml` is a bootstrap/fallback only and must not be applied to a CR-managed cell; there
is no single-voter `ledger.yaml` cell. The image is
`ledger/docker/k8s.Dockerfile` (build from the repository root because the crate has a path
dependency on `match_engine`).

The ledger voter's optional `--status-addr` listener serves `/health`, `/ready`, `/metrics` and the
embedded operational console at `/console/` (the separate ingestor worker's `--status-addr`
serves its own `/health`, `/ready` and `ledger_ingest_*` `/metrics`). The console shows node/cluster
state, Raft replication, accounts,
order intents, holds, outbox records and per-target cursors; it can transfer leadership, request a
snapshot, purge a local log and repair an order intent's engine sequence, confirm or reject a
pending amend (`reconcile-amend`/`reject-amend`) or release its ledger hold.
Set `spec.consoleHost` on a `LedgerService` to render one Ingress to the `status` Service port (7102
in the lab). Console actions are leader-forwarded, so a load-balanced Service may land on any voter;
the Ingress and NetworkPolicy admit the `ingress-nginx` namespace. The lab URL is
`http://ledger.match-eu-1.example/console/`.

The spot console's HTML/CSS/JS live in `ledger/web/console/`. The perpetual, options and delivery
ledgers embed the read-only shared assets in `ledger/web/console-lite/`; they only expose their own state
(`/console/api/summary` and `/console/api/lookup`), so the spot actions above are never reachable
from those listeners.

The `ledger-probe` binary is the live integrity probe. It places a tiny far-from-market
order through the order BFF with `wait_ms: 0` (the per-request override of `--order-wait-ms`), which
returns the BFF's immediate 202 handoff, polls the durable intent until it is open, cancels it, and
sums every user and internal/clearing row from the console snapshot to assert `Σ user + clearing =
0` per asset. It exposes `ledger_probe_handoff_ok`, `ledger_probe_zero_sum_ok`,
`ledger_probe_asset_imbalance{asset}`, `ledger_probe_last_run_timestamp_seconds` and related
counters on `--listen` (default `0.0.0.0:9100`); `/live` stays 200 while `/health` turns 503 on a
failed or stale check. `deploy/ledger-probe.yaml` is the lab Deployment and
`LedgerHandoffProbeFailed`/`LedgerClearingImbalance`/`LedgerProbeStale` are the alerts.

```sh
cargo run --bin ledger-probe -- --once \
  --bff-url http://127.0.0.1:24300 \
  --ledger-console-url http://127.0.0.1:7102

# Continuous mode with Prometheus metrics:
cargo run --bin ledger-probe -- --interval-secs 60 --listen 0.0.0.0:9100
```

The order system enables enforcement per target: the `OrderSystem` CR target carries `ledgerAddr`
(`ledger-ha.<namespace>.svc.cluster.local:7100`) and a stable `ledgerTarget`, and the renderer
copies both into `targets.json`. The same `ledgerTarget` must appear in the ingestor's `--target`
and the dispatcher's `--engine <target>=<engine-addr>=<engine-id>`.

The engine shard NetworkPolicy admits `app.kubernetes.io/name: match-ledger` to the gRPC listener
(HTTP port + 1000) for `EventService.StreamEvents` and `MatchEngineApi`, and admits
`match-order-system` to the same listener. A v1 cell is one Raft group; the BFF shards all share it.

### HA cells (3 or 5 voters)

`LedgerService` defaults to three voters on ports **7100/7101/7102** and is the only ledger cell
in the OrbStack lab. It renders a `ledger-ha` StatefulSet (one PVC per voter,
`podManagementPolicy: Parallel`, retained PVCs, `OnDelete` updates), a headless Service with
`publishNotReadyAddresses: true`, an API Service that selects every voter, a PDB `minAvailable: 2`,
preferred anti-affinity/topology spread and a NetworkPolicy.

Only ordinal 0 calls `--init`; the other voters start empty and receive the initial membership from
the leader. A follower's `ForwardToLeader` response maps the leader's Raft address to its API port
with the `--api-port-offset` rule (default 1 in Kubernetes, so 7101→7100); `LedgerClient` re-dials
the leader pod and caches it, so writes and `min_seq` reads through the multi-voter API Service work
without a leader-only selector. `--status-addr 0.0.0.0:7102` serves `/health`, `/ready`,
`/metrics` and the embedded `/console/`; the kubelet probes use HTTP, so no sidecar is needed.

Pods use `imagePullPolicy: IfNotPresent`; bump the tag on every rebuild (v7, v8, ...) so a
recreated voter does not keep the cached image.

```shell
docker build --platform linux/arm64 -f ledger/docker/k8s.Dockerfile \
  -t matchengine-ledger:arm64-v46 .
kubectl apply -f k8s_control_plane/deploy/ledger-ha-lab.yaml
kubectl apply -f k8s_control_plane/deploy/ledger-ha.yaml
# OnDelete: roll one voter at a time and wait for it to be Ready between deletions.
kubectl -n match-eu-1 delete pod ledger-ha-2
kubectl -n match-eu-1 wait --for=condition=Ready pod/ledger-ha-2 --timeout=120s
kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli \
  --addr ledger-ha.match-eu-1.svc.cluster.local:7100 \
  seed --users 0-2 --fund BTC=10 --fund USDT=1000000
curl -s http://<voter-pod-ip>:7102/ready
```

`k8s_control_plane/deploy/ledger-ha5.yaml` is the five-voter two-failure profile on ports
**7200/7201/7202**, voters 0-4 and PDB `minAvailable: 3`. Use it only when the failure domain must
survive two simultaneous voter failures; three voters are the default. A 4-voter group (3/4) is not
recommended because it tolerates the same one failure as 2/3 with a larger quorum. HPA belongs on
the stateless API/BFF/clearing tiers only; never scale the ledger StatefulSet, because membership
is an explicit Raft operation.

The base NetworkPolicy has no broad node CIDR. The OrbStack lab overlay (`ledger-ha-lab.yaml`)
allows the node/pod CIDR (`192.168.194.0/24`) for kubelet probes and same-node voter traffic; a
production cluster adds its own node/CNI CIDR only if its CNI evaluates kubelet probes against
NetworkPolicy. The base also admits the `match-observability` namespace to the status listener
(7102) for scrapes. Live-validated on OrbStack: leader pod deleted and recreated on its PVC, a direct
follower deposit redirected to the leader and replicated to all three voters, an `OnDelete` roll of
all three with the account preserved, and the PDB allowed one voluntary disruption. The five-voter
cell bootstrapped 5/5 and moved leadership with `ledger-cli transfer-leader`; the isolated-leader
and rejoin path is covered deterministically by the 3-voter partition test.


`cargo bench --bench wire` prints postcard vs JSON encoded sizes and ns/op for the command and
response, plus the old `to_extend` encoder, pooled `Bytes` encoding and prost `vec`/`bytes`
envelope decode A/B; the wire bytes are pinned by test. Results vs the pre-#41c baseline are in
[`docs/PERFORMANCE.md`](../docs/PERFORMANCE.md#ledger-zero-copy-codec-buffer-pool-and-dedicated-runtime-41c-2026-12-22).
`cargo bench --features bench-support --bench accounts` builds 1M users / 2M account rows / 1M
holds, restarts a 55.2 MiB snapshot in ~0.4 s and soaks reads and reserve/release writes at
sub-microsecond p99; the full table is in
[`docs/PERFORMANCE.md`](../docs/PERFORMANCE.md#ledger-1m-account-restart-and-soak-43d).
`cargo bench --features bench-support --bench grpc_accounts` runs the 1M-account gRPC read/write
soak; the measured p50/p99 is in
[`docs/ORDER_SYSTEM_BENCH.md`](../docs/ORDER_SYSTEM_BENCH.md#1m-account-ledger-grpc-soak-41d-2026-12-09).

## ⚙️ Runtime

All four ledger binaries share `matchengine-ledger-kit::runtime::build_raft`: set
`RAFT_CORE_WORKERS` to a positive worker count to run OpenRaft's RaftCore and state-machine apply
worker on a dedicated Tokio runtime; unset or `0` keeps the shared process runtime (the default).
The gRPC API uses zero-copy `bytes::Bytes` protobuf fields and a bounded sharded `BufferPool` for
versioned postcard request/response bodies; the version byte + postcard wire shape and all wire
versions are unchanged.

## 🔌 Compatibility

The spot wire envelope is v7 and snapshots are v9. The new `BridgeWithdraw`
command is appended after `ApplySpotPostings`, and `ReconcileAmend` is appended
after `BridgeWithdraw`. Existing command indices and the snapshot layout are
unchanged. Drain pending transfers on the old workers and stop them. Upgrade
**all spot voters** before starting the new bridge workers. Older voters cannot
replay the new commands. `PendingAmends` is an additive gRPC read; older servers
return `Unimplemented` and the dispatcher disables automatic amend
reconciliation until upgraded.

Standalone multi-shard spot routers (`ingestor --cell ...`) are separate
Deployments and use this gRPC client's `min_seq` read barrier. Roll them with
the ledger servers: a pre-watermark-fix router paired with a server that
reports post-apply watermarks sets `min_seq` one past the applied state,
`GetOrderBySequence` fails its barrier, and the router latches the target
close-only after the unknown-sequence grace window.

Both user and escrow debits now record the original decision in
`seen_external`. Alongside the ordinary withdrawal reference (tag 1), tag 2
records success and tag 3 records insufficient funds. The decision key binds
the reference, user, asset and amount. Retries replay the decision even if
the balance has changed. A legacy withdrawal reference or conflicting request
without a matching decision remains pending for operator reconciliation.
Check the original debit and escrow postings before resolving it. An old
reference alone cannot establish that funds moved.

The `Batch` command/response is the API submit coalescer: the `Submit` handler enqueues a command
and a writer task drains up to 128 already-queued commands into one entry, then up to
`LEDGER_SUBMIT_ENTRIES_PER_WRITE` (default 8) entries into one `client_write_many` call, so one WAL
append/fsync covers many placements while FIFO order is preserved. Apply recurses through the
normal path, so every sub-command keeps its own sequence. Only a new leader writes a `Batch`, so
roll workers off, upgrade every voter, then start workers.

The `SubmitBatch` RPC carries 1..=128 commands as one `Batch` entry and returns one response per
command in order; the edge rejects empty, oversized, nested-`Batch` and over-weight requests before
Raft. It does not change the command wire, so old `Submit` clients keep working; upgrade every
ledger voter before rolling the BFF that calls it. On the bare-metal 3-voter every-append profile it
measures 14.4k intents/s at C=1/batch=128, 155k/s at C=32/batch=128 and 159-161k/s at C=64-128 (see
`docs/RAFT_3NODE_COMPARISON.md`). The BFF's `/api/v1/orders/batch` and
`/api/v1/orders/cancel/batch` use it.

`ClaimOutbox` and `OutboxClaimed` carry the replicated dispatcher lease; `ClaimOutbox` also
increments the record's replicated `attempts` count, which gates quarantine (a record is only
quarantined after an earlier claim). Snapshot v7 stores the replicated outbox leases, the
quarantined outbox state and the replicated target gate. An intent carries the complete engine order
payload, so an older data directory is rejected: wipe the ledger `--data-dir` when moving a
development node across this layout change. There is no mixed wire-version cluster support yet.

## 📌 Dependency pins

OpenRaft `0.10.2` is pinned exactly, together with `openraft-rt = "=0.10.2"` and
`openraft-rt-tokio = "=0.10.2"`. The runtime crates must stay on the same release as the core
crate; the 0.10.x sub-crates are not mix-and-match. The Raft gRPC wire mirror carries OpenRaft's
native `StreamAppendResult` directly (matching the streaming append path), so no
`openraft-legacy` crate or local compatibility response is needed. This is a hard-cutover wire
change: upgrade every voter in the group together (or stop the group first).

## 🗂️ Layout

```text
src/types.rs                 command/response/error/order-intent/event types
src/state.rs                 double-entry state, sequences, cursors and canonical snapshots
src/ingest.rs                engine event task, gRPC/HTTP sources and ledger sinks
src/dispatch.rs              outbox recovery dispatcher and engine gRPC client
src/wire.rs                  versioned postcard encode/decode
src/bin/ledger.rs            node binary (Raft + API + optional CL1 ingest)
src/store/state_machine.rs   RaftStateMachine + durable snapshot
src/network/mod.rs           no-op peer network for single-node runs
src/network/grpc.rs          gRPC Raft transport + server
src/api.rs                   internal gRPC ledger API
src/client.rs                internal gRPC ledger client
src/bin/ingestor.rs          standalone settlement ingestor
src/bin/dispatcher.rs        standalone outbox recovery dispatcher
src/bin/ledger-cli.rs        deposit/seed/account/cursor/resync administration
docker/k8s.Dockerfile        Linux image with all four binaries
tests/single_node.rs         one-node Raft/restart/API/event tests
tests/ingest_e2e.rs          real engine -> event stream -> ledger settlement
tests/dispatch_e2e.rs        committed PlaceIntent -> engine -> BindOrder recovery
tests/cluster.rs             three-voter replication/failover and place/fill/cancel test
benches/wire.rs              serialization microbenchmark
```
