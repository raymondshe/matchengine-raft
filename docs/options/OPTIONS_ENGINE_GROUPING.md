# Options engine grouping — supervisor mode vs. multi-book

**Status:** design decision, 2026-12-09; S1/S2 and the risk/expiry worker supervisors are
implemented and live, 2026-12-10. This note records the engine-placement debate for the options
product. The matching engine itself is unchanged: one single-symbol engine process and one
Raft group per contract. The question is how those processes are packed and managed.

## 1. Problem

One underlying has many expiries, and a daily-expiry venue rotates 0DTE contracts every day. A
normal chain has tens of contracts; a large chain can have hundreds. Options volume per contract is
low compared with spot/perp, so a dedicated 3–4 pod Raft group per contract is too expensive.

The requirements are:

- manage a dynamic symbol set (list, expire and rotate contracts daily);
- keep the matching engine's existing single-symbol semantics and isolation;
- avoid one pod set per contract;
- keep the add/remove path cheap and reversible;
- retain per-contract ledger targets, market-data feeds and expiry/risk workers;
- leave a path to much denser packing if the live chain grows.

## 2. Options

| Shape | Pods for 20 contracts | Pods for 100 | Pods for 400 | Engine change | Add/remove cost |
|---|---:|---:|---:|---|---|
| **Dedicated** (compatibility) | 60 (3 per contract) | 300 | 1,200 | none | new 3-pod Raft group per contract |
| **Supervisor packing** (current reference) | **3** (1 shard) | **15** (5 shards) | **60** (20 shards) | none | one child process per pod; no pod restart |
| **Multi-book group** (deferred) | **3** | **3** | **3** | multi-book state machine, reads/events/tap | add/remove a book |

Assumptions: 3 voters per group/shard, one contract = one child process per pod. The table uses
the conservative 20-process cap; the live QQQ lab cell uses the full-chain profile
`maxProcessesPerPod = 100` and 82 contracts in one 3-pod shard. The validator permits up to 128
child processes per pod for the lab; production should keep the measured cap. A 4-voter
production profile scales the pod counts by 4/3.

The supervisor path already exists for packed spot/perp shards: `match_supervisor` reads
`processes.json`, starts one single-symbol engine child per symbol on each pod, and adds/removes a
child without recreating the pod. That is the right reuse for options now. It removes the
per-contract pod set, which was the original objection, while keeping the engine unchanged.

Multi-book is the only shape that keeps a **3-pod set for hundreds of contracts**, but it is a
matching-state-machine project, not a deployment change. It is deferred until the live contract
count or the shard/stream count justifies it.

## 3. Recommended shape: supervisor family shard

One **family supervisor shard** is a `SymbolShard` with `class: packed`,
`packing.mode: supervisor` and 3 pods (4 in a production profile). Every pod runs one engine child
per contract; each contract's Raft group has one voter on each pod.

```text
OptionUnderlying QQQ
  family supervisor shard: me-qqq-options (3 pods)
  pod-0: child(C450) child(P450) child(C500) child(P500) ...
  pod-1: child(C450) child(P450) child(C500) child(P500) ...
  pod-2: child(C450) child(P450) child(C500) child(P500) ...

Each contract group = {pod-0, pod-1, pod-2} = 3 voters
```

By default the shard is per **underlying or capacity bucket**: all expiries of QQQ share the same
3 pods, and a new daily expiry adds children, not pods. When the shard reaches
`maxProcessesPerPod` contracts, the control plane creates another shard (for example
`me-qqq-options-2`) and places the next expiry/strike bucket there. For a liquid daily chain with
20+ strikes per date, set `OptionLedgerService.spec.listing.placement.shardPerExpiry: true`; the
operator then clones the template to `<shard>-<underlying>-<YYMMDD>` so each expiry chain gets its
own 3-pod supervisor, child budget, NATS subject suffix and stream range. The chain catalog still
hides the physical shard from the terminal.

### 3.1 Control-plane shape

No new engine CRD is required. Extend the existing per-underlying options cell with an engine
block (design):

```yaml
apiVersion: matching.io/v1
kind: OptionLedgerService
metadata:
  name: qqq-options
spec:
  underlying: QQQ
  engine:
    mode: supervisor          # dedicated | supervisor
    shard: me-qqq-options
    voters: 3                 # 3 lab / 4 production
    maxContractsPerPod: 20    # production cap; lab full-chain 100 (validator ceiling 128)
    image: matchengine-raft:k8s-nats-arm64-v12
    release: { wireVersion: 7, snapshotVersion: 11 }
    placement: per_underlying # per_underlying | expiry_bucket
```

With `mode: dedicated` the current one-shard-per-series behavior is unchanged. With
`mode: supervisor` the control plane derives one supervisor `SymbolShard` per underlying/capacity
bucket and one `TradingSymbol`/`SymbolDeployment` per contract; users do not author the
per-contract engine CRs. If several small underlyings must share a shard, add an optional
`OptionEngineShard` object and reference it from each cell; the default remains one shard per
underlying. `placement.shardPerExpiry` is the explicit per-date variant: the operator creates one
clone per expiry, so a 21-strike daily chain uses its own 3-pod shard.

The placement planner computes `ceil(contracts / maxContractsPerPod)` shards, fills free slots
before creating a new shard, and rebalances only at expiry boundaries. A new daily expiry goes to
the shard with free slots for the underlying, or to a new shard when full.

### 3.2 Allocation

For every contract:

- one `TradingSymbol` and one `SymbolDeployment`, both logical; `SymbolDeployment.spec.shard`
  points at the family supervisor shard;
- a unique slot in the shard, `0..maxProcessesPerPod-1`;
- `httpPort = shard.network.httpBasePort + slot`, `raftPort = httpPort + 1000`;
- `raftIdOffset = shardBase + contractIndex × voters`; the child starts with
  `--id <pod ordinal> --id-offset <raftIdOffset>`, so its Raft IDs are unique within the shard;
- an immutable contract slug used as `--instance-prefix`; the data directory is
  `<data-dir>/<slug>-<id>`. Slugs and contract IDs are never reused;
- a unique feed registration/stream and a `MarketDataRegistration` per contract;
- a per-contract ledger target; the engine member set is the shard headless service plus the
  contract's child port on each pod;
- prefer `symbol_id = contract_id` (both are immutable `u32`s and a contract id is never reused);
  otherwise allocate a unique `u32` per shard/contract and persist it in the contract and
  `LiveContract` record.

A slot/port may be reused only after the previous child has stopped and its data directory has been
archived or deleted. Prefer a fresh slot or a new shard for a new expiry; do not let a new contract
adopt an old Raft group's WAL/snapshot.

### 3.3 Daily expiry rotation

1. **Listing.** Create the new `OptionExpiry`/`OptionSeries` contracts, allocate slots, create the
   per-contract `TradingSymbol`/`SymbolDeployment`, and update `processes.json`. The supervisor
   starts the new children on every pod; the existing children keep their PIDs, listeners and data
   directories. The operator initializes each new Raft group, applies `ConfigureSymbol`, registers
   the feed and waits for `ready` before enabling the BFF target.
2. **Trading.** Orders flow through the normal per-contract intent/outbox path. The dispatcher and
   ingestor resolve the contract's member set and follow its leader.
3. **Expiry.** Close-only → cancel working orders → expiry halt → settle → delist. Disable the
   `SymbolDeployment`; the supervisor sends SIGTERM to that child, the target is removed, the feed is
   retired and the data directory is retained for the retention window.
4. **Next day.** Repeat on the same pods. If the shard is full, place the new expiry in a new shard;
   rebalance only at expiry boundaries.

This is the same zero-impact add/remove path the spot supervisor already provides. The cost is one
process and one Raft group per contract, not one pod set.

### 3.4 Routing and workers

- **BFF/options-dispatcher/options-ingestor:** per-contract member set; follow the per-contract
  leader. No per-contract leader Service is required.
- **Dispatcher:** groups writes by contract/target. It cannot coalesce one engine `Batch` across
  contracts because each contract is a different engine process; options volume is low enough that
  this is acceptable. A shared channel pool keyed by endpoint avoids duplicate connections.
- **Ingestor:** one stream per contract, bounded by `--max-inflight` and target concurrency. A
  family gateway can reduce connection count later without changing the ledger contract.
- **Dynamic target catalog:** a `LiveContract` billboard (or the options ledger contract list)
  hot-adds the target/member set so a new strike does not restart the BFF, dispatcher or ingestor.
- **Workers:** `options-risk`, `options-expiry`, `options-dispatcher`, `options-ingestor` and
  `options-bridge` run as children of one `options-worker-supervisor` per cell (one batched expiry,
  one batched risk and the three singletons; five children in the live QQQ chain), so the chain
  uses one worker pod and the worker count does not grow with contracts. A listing rotation
  replaces one child and the supervisor bounds how many children start/stop per tick.
  Per-contract Deployments remain the compatibility/diagnostics fallback; that is independent of
  engine placement.

The options preflight (`render.rs`) accepts both `class: dedicated` and
`class: packed`/`packing.mode: supervisor`. The supervisor branch uses the shard headless Service
plus the contract's child port and resolves the per-contract member set; the dedicated branch keeps
the `<shard>-leader` address and is unchanged.

### 3.5 Failure and upgrade

- A pod loss removes one voter from every hosted contract group but leaves quorum 2/3 (3 voters) or
  3/4 (4 voters). All contracts on the pod recover through normal Raft catch-up.
- A child crash restarts only that child; the supervisor backs off and reaps it without touching the
  other contracts.
- An upgrade rolls one pod at a time; every hosted contract group loses one voter, recovers, then
  the next pod. A compatible release is required for the whole shard.
- Adding a contract does not change the pod template; removing one does not either.

### 3.6 Capacity and tuning

- Conservative cap: `maxProcessesPerPod = 20`; a shard hosts at most 20 contracts. A curated
  20-contract chain uses one 3-pod shard; 40 contracts use two shards (6 pods); 100 contracts use
  five shards (15 pods). The lab full-chain profile raises the cap to 100 (validator ceiling 128),
  so the live 82-contract QQQ chain uses one 3-pod shard with 82 child processes per pod. Keep the
  20-process default for production until the larger profile is measured.
- A 500-strike chain is currently a terminal rendering stress fixture; if it is also a live listing
  target, that is the multi-book trigger. Listing hundreds of contracts with supervisor packing
  costs tens of shards.
- Per-contract footprint can be reduced with smaller `--max-events`, snapshots, WAL segments and
  connection limits. The supervisor currently passes one global `--max-events`/quota to every
  child; optional per-process `maxEvents`/`maxInflightWrites`/snapshot settings in `processes.json`
  remain an open tuning follow-up for small option books. Measure before raising the 20-process
  cap; do not assume 50 or 100 is safe.
- Split a large chain by expiry window or strike bucket. A hot contract or expiry can be moved to a
  dedicated shard without changing the ledger or terminal.

## 4. Deferred alternative: multi-book engine group

If the live chain must fit hundreds of contracts in a 3-pod set, process packing is not enough. A
multi-book group is:

- one Raft group per cell/underlying/capacity bucket;
- one engine process per pod (3 pods);
- one `OrderBook` and one `SymbolConfig` per contract inside the process;
- a per-book sequence for order keys and market-data frames; the Raft log index/ordinal remains the
  global total order for the ledger;
- symbol-scoped reads (`orderbook_depth:<symbol>:<levels>`,
  `orderbook_orders_by_owner:<symbol>...`, `symbol_config:<symbol>`), and events carrying
  `symbol_id`;
- one market-data tap with a shadow book/bar stream per contract, publishing each contract's
  existing feed coordinates;
- a `RemoveBook` command only after the book has no live orders and the ledger has drained the
  contract;
- snapshot v12/wire v8 as an opt-in multi-book mode, leaving the spot/perp single-book path
  unchanged;
- one dispatcher/ingestor per group, batching several contracts per engine entry and routing by
  `symbol_id`.

Implementation slices if it is started:

- **E1** engine multi-book state machine, add/remove book, per-book sequence, symbol-scoped reads,
  snapshot/restart and property tests while preserving single-book mode;
- **E2** options ledger/BFF family target and `symbol_id` routing; group-scoped ingest cursor;
- **E3** control plane `OptionEngineGroup`/engine block, book catalog and chain revision;
- **E4** worker consolidation (one expiry worker per expiry, one risk worker per underlying);
- **E5** live OrbStack group, daily rotation, pod-loss/upgrade/rollback;
- **E6** optional hot-contract split/migration.

It remains a separate engine project and is not required for the supervisor path.

## 5. Decision and trigger

**Decision (2026-12-09):** use the existing supervisor mode as the options engine placement. Reuse
`match_supervisor`, `SymbolShard.packing.mode: supervisor`, `processes.json`, per-contract
`SymbolDeployment` and the per-contract member-set routing. Do not build a multi-book engine for
V1.

**Revisit multi-book when any of these is true:**

- the production contract count per underlying regularly exceeds the measured process cap
  (the lab full-chain profile is 100 contracts per shard; the conservative default is 20);
- the shard/stream/process count or daily child churn becomes an operational burden;
- per-contract processes cannot meet the measured memory/CPU/file-descriptor budget at the chosen
  cap;
- a product requirement needs hundreds of contracts in one 3-pod failure domain.

Until then, supervisor packing gives the best reuse: no engine change, per-contract isolation,
zero-pod-restart add/remove and a stable 3-pod set per shard.

## 6. Open questions

1. Target live contract count per underlying and how many expiries are listed at once.
2. Whether `maxProcessesPerPod` can be raised above 20 for low-volume option children after a
   measured resource test.
3. Slot-reuse policy and the retention window for expired child data directories.
4. Whether the BFF/dispatcher/ingestor should use per-contract members or a family gateway first.
5. Worker consolidation: per-contract vs per-expiry expiry workers and per-underlying risk workers.
6. The exact multi-book trigger and whether the first implementation is per-underlying or a shared
   cell bucket.
