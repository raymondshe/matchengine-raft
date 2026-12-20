# Options trading system — architecture and V1 design

**Status:** implemented V1 slices, 2026-12-09 (design document). The V1 options ledger slice is implemented in
[`options_ledger/`](../../options_ledger/README.md): contracts/bootstrap, USD collateral and the
spot bridge, risk policy/checkpoint/mark, premium and stress-IM reservation, the intent/outbox with
dispatcher and ingestor, signed positions and paged expiry settlement. The off-ledger pricer/risk
service (`options-pricer`) is implemented as well: Black-Scholes marks, IV/Greeks, the stress
checkpoint, source guards, NATS mark view and the HTTP chain/surface read model. The order-entry
BFF and its Binance-compatible `/eapi/v1` REST subset are implemented as well
(`order_system/src/options_api.rs`, `order_system/src/eapi.rs`): options targets reserve
premium/stress IM through the intent outbox, the dispatcher remains the sole engine writer, and
account/position/margin/chain/order reads are exposed natively and through the compatibility
surface. The `options-expiry` and `options-risk` workers are implemented as well: close-only/expiry
halt and order cancellation, source-quorum settlement price, paged settlement, and the
health-triggered forced close with the insurance/shortfall waterfall. The options control-plane
CRDs and the `OptionLedgerService` cell renderer/API/GUI are implemented (#51a); the family
supervisor's discovery registration/ready gate, dynamic NATS feed and drain/restart behavior
(#51b) and the listing/expiry lifecycle with metrics/alerts (#51c) are landed. The chain-first
terminal is implemented through #52c: windowed 500-strike chain, contract/underlying chart,
WebSocket book/tape with BFF fallback, add-margin/collateral flow, strategy builder/IV surface,
mobile bottom sheet and the live QQQ/USD walkthrough. The private user-data stream
(`/private/stream`) is implemented (#49c). **Design revision (2026-12-09):** the options engine placement reuses the existing
**supervisor mode** already used by packed spot/perp shards. One 3-pod **family supervisor shard**
per underlying/capacity bucket runs one single-symbol engine child per contract per pod; each
contract group has one voter per pod. Adding/removing a daily-expiry contract updates
`processes.json` and starts/stops one child per pod, with no pod restart and no multi-book engine
change. Dedicated shards remain for hot/single contracts. S1/S2, the risk/expiry worker
supervisors, the S3 LiveContract-driven target catalog, the S4 readiness/add/remove/roll drills and the S5 rotation/failure/rollback drills are implemented and live
(§2.2 and `TODO.md`). The live QQQ chain runs
82 contracts in one 3-pod family shard. The full comparison is in
[`OPTIONS_ENGINE_GROUPING.md`](./OPTIONS_ENGINE_GROUPING.md).
The condensed product survey and
feature inventory summary are in [`OPTIONS_SYSTEM_SURVEY.md`](./OPTIONS_SYSTEM_SURVEY.md); this document
owns the component architecture, data contracts, lifecycle flows and acceptance gates.

**Scope:** a centralized, exchange-operated options market on the existing matching-engine,
spot-ledger, market-data, BFF, terminal and Kubernetes control-plane stack.

**Diagram:** [interactive architecture](./options-system-architecture.html) ·
[static SVG](./options-system-architecture.svg)

[![Options system architecture](./options-system-architecture.svg)](./options-system-architecture.html)

---

## 1. V1 decisions

| Decision | V1 shape |
|---|---|
| Exercise / settlement | **European, cash-settled** |
| Underlying | one liquid ETF/fiat underlying first (**QQQ/USD reference example**; crypto underlyings use the same model) |
| Premium / settlement / collateral | the target quote asset: **USD for QQQ/USD**, USDT for crypto (asset fields explicit, not hardcoded) |
| Matching | single-leg central limit order book; price-time priority |
| Contract grouping | **one single-symbol match engine process/Raft group per contract**, managed by a contract-family supervisor that **reuses the existing supervisor mode**: one 3-pod `SymbolShard` per underlying/capacity bucket, one engine child per contract per pod, each contract group 3 voters. Adding/removing a contract updates `processes.json`; no pod restart and no multi-book engine state change. Dedicated shards remain for hot/single contracts; multi-book is a deferred alternative ([grouping note](./OPTIONS_ENGINE_GROUPING.md)). |
| Market-data discovery | the family supervisor **registers each new contract** with the market-data service; the service adds the feed, WebSocket streams and TDengine history without a restart; trading waits for the feed-ready ack ([design](../MARKET_DATA_DISCOVERY.md)) |
| API surface | **Binance Options-compatible `/eapi/v1`** public/private subset, `/market`/`/public`/`/private` WebSocket streams and native `/options/v1` chain/margin/risk extensions ([REST design](./OPTIONS_BINANCE_API.md), [stream design](./OPTIONS_WEBSOCKETS.md)) |
| Ledger authority | a **separate `options_ledger` Raft group per underlying**; collateral enters through the existing spot bridge pattern |
| Pricing / mark | off-ledger `options-pricer`; IV surface, mark and Greeks; only decisions/checkpoints reach the ledger |
| Expiry | a leader-elected `options-expiry` worker drives cutoff, halt/cancel, settlement-price record, auto-exercise and cash settlement |
| Short-option margin | **stress-based initial/maintenance margin** with policy leverage caps (5× standard / 8× market maker proposed); writers may use margin for selling; long premium paid in full; portfolio/SPAN later ([design](./OPTIONS_MARGIN_AND_LEVERAGE.md)) |
| Contract unit | **100 shares per QQQ/USD contract** (`unit` in contract terms); API quantity is contracts, price is per share |
| Complex flow | CLOB first; RFQ, blocks, combos and auctions are a later service |
| User auth / KYC | postponed with the platform's user-management work; numeric user IDs remain the demo boundary |

**Product non-goals for V1:** American exercise, physical delivery, complex order books, cross-product
portfolio margin, on-chain consensus, and a retail brokerage/KYC stack.

The contract terms, status machine, fee schedule and risk parameters are immutable once a series is
listed; a changed deliverable creates a new contract ID rather than mutating a live contract.

---

## 2. Components

```text
terminal / API
     │ chain + order ticket
     ▼
options BFF ──► options ledger (premium/collateral/positions/outbox)
                     │
                     ├─ contract-family supervisor ──► family supervisor shard
                     │                              (3 pods; one single-symbol engine
                     │                               process per contract per pod)
                     │        └─ register/ready ──► market-data discovery
                     ├─ options dispatcher ──► family supervisor shard
                     │                              │
                     │                              ▼
                     └──── options ingestor ◄── ordered fills/lifecycle
                     │
                     ├─ expiry & settlement worker
                     ├─ pricing/risk service
                     ├─ spot collateral bridge
                     └─ async PostgreSQL projection

pricing/risk ──► NATS mark/IV/Greeks ──► market-data service ──► chain WS/history
control plane ──► contracts, expiries, risk policy
```

### 2.1 Contract registry and control plane

The control plane owns immutable reference data and the listing/expiry calendar. The catalog
implements these CRDs:

- `OptionUnderlying` — index/underlying identity, quote/settlement assets, index sources.
- `OptionSeries` — underlying, expiry, strike, right, exercise/settlement style, multiplier,
  tick/lot, fee schedule, margin policy, listing status.
- `OptionExpiry` — last trading time, cutoff, settlement window, settlement source/fallback,
  auto-exercise rule, delisting time.
- `OptionsRiskPolicy` — price bands, position/exercise limits, stress parameters and margin tiers.
- `OptionLedgerService` — the options cell, engine placement/shard, workers and console host link.

The control plane writes listing/activation commands to the options ledger (the ledger stores the
contract snapshot used for validation). The engine receives contract specs through the dispatcher;
the ledger remains the reference authority for contract state. The options cell
(`OptionLedgerService`) also carries the engine-placement block (`mode: dedicated|supervisor`,
`shard`, `voters`, `maxContractsPerPod`, image/release and placement policy); in supervisor mode
the control plane derives the per-contract `TradingSymbol`/`SymbolDeployment` resources. The
shape is sketched in [`OPTIONS_ENGINE_GROUPING.md`](./OPTIONS_ENGINE_GROUPING.md) §3.1.

### 2.2 Contract-family supervisor and engine placement

The match engine remains **one single-symbol engine process / Raft group per contract**. For the
options product we reuse the existing **supervisor mode** (already used by packed spot/perp shards)
instead of adding a multi-book matching state machine:

- one `SymbolShard` with `class: packed` and `packing.mode: supervisor` per underlying or capacity
  bucket;
- 3 pods in the lab (4 is a production option);
- every pod runs **one engine child process per contract**;
- each contract's Raft group has one voter on each pod (3 voters in the lab);
- adding/removing a contract changes `processes.json` and starts/stops one child per pod; the pod
  template and the other contracts are untouched.

This removes the per-contract pod set (the original cost) while preserving per-contract isolation,
independent child restart and the existing single-symbol engine semantics. The full comparison,
capacity table, allocation rules and multi-book alternative are in
[`OPTIONS_ENGINE_GROUPING.md`](./OPTIONS_ENGINE_GROUPING.md).

```text
OptionUnderlying QQQ
  family supervisor shard: me-qqq-options (3 pods)
  pod-0: child(C450) child(P450) child(C500) child(P500) ...
  pod-1: child(C450) child(P450) child(C500) child(P500) ...
  pod-2: child(C450) child(P450) child(C500) child(P500) ...

Each contract group = {pod-0, pod-1, pod-2} = 3 voters
```

#### Capacity

`maxProcessesPerPod` is the shard's contract cap: one child per contract per pod. The conservative
default is 20 (a curated 20-contract chain uses one 3-pod shard; 40 use two shards / 6 pods; 100 use
five shards / 15 pods). The lab full-chain profile raises the validator ceiling to 128 and runs the
live QQQ chain's 82 contracts in one 3-pod shard with 82 child processes per pod. Keep the
20-process default for production until the larger profile is measured. A 500-strike chain is
currently a terminal stress fixture; if it is also a live listing target, that is the multi-book
trigger. Above the cap, split by expiry window or strike bucket into another family shard; the
chain catalog hides the physical placement. A dedicated single-symbol shard remains available for a
hot contract or expiry.

#### Allocation and daily rotation

- One `TradingSymbol`/`SymbolDeployment` per contract, with a unique slot in the family shard.
- `httpPort = shard.httpBasePort + slot`; `raftPort = httpPort + 1000`.
- `raftIdOffset = shardBase + contractIndex × voters`; child ID = offset + pod ordinal.
- Immutable contract slug as `--instance-prefix`; data directory `<data-dir>/<slug>-<id>`; never
  reuse a slug for a new contract. A slot/port is reused only after the old child has stopped and
  its data directory has been archived or deleted.
- Unique per-contract feed registration/stream and ledger target. The BFF/dispatcher/ingestor
  resolve the contract's member set from the shard headless Service plus its child port and follow
  the per-contract leader; no per-contract leader Service is required.
- Daily expiry: create the new contracts and `SymbolDeployment`s, update `processes.json` and let
  the supervisor start the new children; initialize each new Raft group, apply `ConfigureSymbol`,
  register the feed and wait for `ready`; then enable the BFF target. At expiry, close-only, cancel,
  settle and delist, disable the deployment, let the supervisor SIGTERM the child, retire the feed
  and retain its data directory. The 3 pods stay in place. The automated listing calendar,
  deterministic IDs and zero-restart pickup are implemented in
  [`OPTIONS_DAILY_EXPIRY.md`](./OPTIONS_DAILY_EXPIRY.md); the planner runs in the existing
  `match-operator`, not a dedicated controller. R0 (ledger dead-state removal), D0 (additive schema
  + read-only planner endpoint), D1a/b (materialization, `openTs`, readiness/projections), D2
  (zero-restart pickup), D3 (ledger-aware settlement/retirement) and R1–R4 (bounded state, mark
  filtering, archive, reduce-only guard) are landed; D4 is verified on the OrbStack quickstart (40 contracts/11 expiries, zero pod restarts across a `liveExpiries` 2→10 rotation).

#### Worker supervisors and pod allocation

`options-risk`, `options-expiry`, `options-dispatcher`, `options-ingestor` and `options-bridge` are
stateless loops. The control plane renders **one** `options-worker-supervisor` pod per
`OptionLedgerService`, not one pod per component and not a Deployment per contract. The pod mounts
a single `workers.json` plus one `expiry-N.json` per worker shard; each entry names its own binary.
The workers are **batched**: one `options-risk` child takes a repeated `--contract` list, and one
`options-expiry` child reads the per-contract terms (open/cutoff/settlement window, source quorum,
static price) from `expiry-N.json`. `spec.workers.contractsPerWorker` (default `0` = one child per
worker type for the whole cell) optionally shards a very large chain. The supervisor starts/stops at
most `rolloutBatch` children per reconcile tick (`--max-starts-per-tick`/`--max-stops-per-tick`,
default 8), restarts failures with bounded backoff and exposes `/health`, `/ready` and `/processes`.
Adding a date or strike updates only the ConfigMap; the risk child's args change and the expiry
child's content-hash name changes, so the supervisor replaces just that child. The pod template and
resource requests stay fixed, so daily rotation is still a zero-rollout operation. `supervisor` is
the default worker mode; the per-contract Deployment mode remains the compatibility/diagnostics
fallback.

Pod allocation per options cell (one `OptionLedgerService` per underlying; the ledger reference is
`deploy/options-qqq.yaml` and the lab profile is `deploy/quickstart/platform.yaml`):

| Workload | Pods | Contents | CPU request / limit | Memory request / limit |
|---|---|---|---|---|
| `options-ledger` | 1 lab / 3 production | Raft voters + status console | `spec.resources` (lab `50m` / `500m`) | `spec.resources` (lab `96Mi` / `384Mi`) |
| `options-worker-supervisor` | **1** | 1 batched expiry + 1 batched risk child (one per `contractsPerWorker` shard) + dispatcher + ingestor + bridge | `100m` / `1` (quickstart `200m` / `1`) | `256Mi` / `1Gi` (quickstart `512Mi` / `1Gi`) |
| `options-pricer` | 1 | off-ledger pricer + index-feed sidecar | `10m` / `250m` | `32Mi` / `128Mi` |

The engine family shard scales with contracts; the worker tier does not. The default combined child
count is **5** (one batched expiry, one batched risk and the three singleton workers) regardless of
chain size; `contractsPerWorker: N` adds one expiry/risk child per N-contract shard. The measured
quickstart cell with 146 contracts runs in one pod at about **50m CPU / 390Mi memory** in the old
295-child layout after the 2026-12-12 cadence tuning (it was ~117m before); the batched 5-child
layout removes the per-child scheduler/gRPC-channel cost on top of that, inside the 200m/512Mi
request and 1 CPU/1Gi limit. The idle cadence is deliberately coarse: `workers.pollMs` defaults to
1 s (expiry sweep and the engine `Events` long-poll re-issue; the long-poll still returns as soon
as the event log advances, so fills are not delayed) and `workers.riskIntervalMs` defaults to 2 s.
The risk child caches each immutable contract spec for 30 s and shares one `riskMaxDecisions`
write budget across contracts with a rotating cursor (the ledger re-validates the phase, band and
mark on every decision). The supervisor also replaces a running child when its args/binary change,
not only when it is added or removed, so a cadence/target edit applies without rolling the pod. At
the old 250 ms/1 s settings the same cell spent ~120-150m CPU; the 146 expiry children and 146 risk
children each waking 4x/s or 1x/s were the cost, not the supervisor process itself. The batched
children remove that per-child polling cost.
The 82-contract production reference uses the `100m`/`256Mi` request with a `1`/`2Gi` limit. The
renderer keeps the 1,024-child safety cap and rejects a pathological combination, asking for a
larger `contractsPerWorker`, another `OptionLedgerService`, or per-contract mode instead of
silently truncating workers. The supervisor
signals all children in parallel on shutdown and the pod uses a 60 s termination grace period. The
`workers` role is admitted to the options ledger API, and the spot ledger policy admits the
options-bridge child to the escrow API.
Each expiry child caches the
replicated contract spec for 30 s and invalidates it on every status write, so a 1 s poll does
not turn into one ledger read per contract per tick; it logs a line on phase changes and while
cancelling/settling rather than on every poll. On the 146-contract quickstart this moved the expiry
supervisor from ~115m to ~34m and the options ledger from ~131m to ~36m (60 s averages), and a
settled contract is returned without submitting another settlement page.

#### Failure and upgrade

A pod loss removes one voter from every hosted contract group but leaves quorum 2/3 (or 3/4 with
four voters). A child crash restarts only that child. An upgrade rolls one pod at a time; every
hosted contract group loses one voter, recovers, then the next pod. The shard release must be
compatible across all hosted contracts.

#### Deferred alternative: multi-book engine group

If the live chain must fit hundreds of contracts in a 3-pod set, supervisor packing is not enough.
A multi-book group (one Raft group, one process per pod, one `OrderBook` per contract) is the only
shape that meets that; it requires a multi-book state machine, symbol-scoped reads/events and a
per-book market-data tap. It is a separate engine project (E1–E6 in the grouping note) and is
deferred until the live contract count or shard/stream count justifies it. The current single-book
spot/perp path stays unchanged.

#### Current implementation and slices

The control plane now accepts a packed supervisor family shard, renders one slot Service per
contract and the supervisor `processes.json`, and the options BFF/dispatcher/ingestor use the
per-contract member set and follow the leader. The live QQQ `qqq-261225` chain runs all 82
contracts (400..800, 10-point strikes, calls and puts) in one 3-pod shard with 82 child processes
per pod. The remaining slices are:

- **S3 (implemented 2026-12-12)** — `LiveContract`-driven dynamic target catalog. The operator
  annotates the reloadable `<cell>-targets` and `<system>-options-targets` files with a root
  `catalogRevision`, a `groups` array and per-target `group`, `phase`, `chainRevision` and
  `liveRevision` from the LiveContract projection. The BFF/dispatcher/ingestor parse the revision
  and keep reloading by content hash, so a new strike hot-adds without a rollout. #53c (2026-12-14)
  adds the per-family `OptionChainExpiry.revision` and `LiveContract.status.group`; the terminal
  re-seeds a chain only on that family revision, and the dispatcher skips an annotation-only file
  change. `LiveContract.status.chain_revision` remains the cell revision from
  `OptionLedgerService.status.chain.revision`, and `status.family_shard` carries the supervisor
  shard name, phase, readiness, replica count and per-pod child count.
  Live evidence (2026-12-12): 146/146 targets annotated at `catalogRevision` 364 across four
  family shards; the BFF, dispatcher and ingestor each logged exactly one revision-364 reload and
  no reload on idle reconciles, so an unchanged projection costs nothing and a new contract only
  changes the file.
- **S4 (done 2026-12-14)** family-shard readiness, add/remove/drain and one-pod roll drills. The
  live quickstart `quick-options-261214` shard passed all four phases via
  `scripts/options-supervisor-drills.sh`: sample contracts were 3/3 with a leader and ready
  `LiveContract`; a temporary contract started on all pods while existing contracts kept quorum;
  removal drained the child and restored the process set; pods 2/1/0 were replaced one at a time
  while every sample kept a leader and >=2 voters and returned to 3/3 before the next pod. The
  drill also fixed a discovered-symbol stop bug: `TaskGuard::disarm` makes a per-symbol feed stop a
  controlled drain instead of a critical market-data failure, so add/remove no longer restarts the
  market-data process.
- **S5 (done 2026-12-14)** live multi-expiry QQQ rotation and failure/rollback evidence. The
  quickstart cell rotated `liveExpiries` 3 -> 4, materialized `qqq-261217` with 42/42 contracts,
  grew the BFF catalog 4 -> 5 expiries and kept every pre-existing pod un-restarted; rollback
  removed the date's bindings/CRs/shard, returned the chain and BFF to 4 expiries and kept the
  existing dates ready. An invalid strike spacing raised the plan conflict
  `invalid_strike_spacing`, left the chain at 4 expiries and was restored without a partial date.
  Drill: `scripts/options-expiry-rotation-drills.sh failure|add|rollback|status`.

`deploy/options-qqq.yaml` is the supervisor full-chain reference.

### 2.3 Options ledger

A separate `options_ledger` crate/Raft group per underlying, with its own wire and snapshot versions:
premium accounts, collateral, positions by contract, holds, order intents/outbox and the exercise/
settlement state. It reuses the spot/perp ledger patterns — double-entry, exact `Fixed`, idempotent
commands, claim/lease dispatcher, ordered event ingest, snapshots and backup digests — but not their
schemas or release trains.

Collateral enters from the spot ledger through an idempotent bridge (the quote asset escrow →
options collateral; USD for QQQ/USD). Perp collateral can be added later through the same
bridge/aggregator contract. The options ledger is the authority for premium, collateral, positions
and settlement, never the engine or PostgreSQL.

The ledger's status listener also serves a read-only `/console/` (node/cluster state, accounts,
positions, orders, contracts, outbox/leases and the bridge) with `/console/api/summary` and
`/console/api/lookup` as its JSON reads. `OptionLedgerService.spec.consoleHost` adds the manager
link; the console has no command or write surface.

### 2.4 Dispatcher and ingestor

- The BFF creates a durable `PlaceOptionIntent`/cancel/amend; the ledger reserves premium/collateral
  and writes the outbox record in the same entry.
- `options-dispatcher` claims outbox records under a replicated lease, groups a page by engine
  target (contract), and is the **sole engine writer**. It coalesces orders into one engine `Batch`
  and binds/rejects the result in one ledger `Batch`. With supervisor packing, a contract is a
  separate engine process, so one batch never mixes contracts; options volume is low enough that
  this is acceptable, and a family gateway can reduce connections later.
- `options-ingestor` consumes ordered engine fills/lifecycle events once per engine stream (one
  stream per contract in supervisor mode), resolves sequence→contract→ledger order, and applies one
  idempotent `ApplyOptionEvents` page per cell. Target concurrency and `--max-inflight` bound the
  stream set.
- A sequence→cell router is added only when the options ledger is user-range sharded.

### 2.5 Pricing, volatility and risk

`options-pricer` is an implemented off-ledger service ([`options_ledger/`](../../options_ledger/README.md)):

- consumes underlying/index quotes, forward/rate/dividend inputs and current option quotes;
- computes bid/ask IV, a per-expiry/right surface, fair/mark premiums and Greeks;
- publishes a latest-value NATS view and a chain read model;
- applies source quorum, outlier, staleness and deviation guards;
- writes only coarse checkpoints or decision evidence to the ledger.

**Writers may post margin instead of the full option notional.** Long options are paid in full.
Short puts may instead be cash-secured by posting the strike notional; short calls require margin
(a quote-asset-only naked call is not riskless). For a margin short, with
`N = max(S,K) × multiplier × contracts`, the initial margin is

```text
IM = max(1.10 × worst stress loss, 10% × N, N / leverage_cap)
MM = max(0.80 × worst stress loss, 8% × N)
```

where the QQQ/USD example moves spot ±20% and implied volatility +10 points (crypto profiles may
use wider stress). The leverage cap is a policy ceiling (proposed 5× standard, 8× approved market
maker); the stress requirement usually binds first, so effective leverage is 5× at the standard cap
and about 5.3× at the 8× cap for at-the-money QQQ/USD options; deep out-of-the-money strikes can
reach the cap. Premium is **not**
the margin base: a cheap out-of-the-money option would otherwise imply extreme leverage.

V1 uses one quote-asset margin account per underlying (USD for QQQ/USD) and sums per-position
requirements; it does not net spreads or count long-option value as collateral. The `options-risk` worker computes the stress
values off-ledger and submits a bounded replicated mark/IV/stress checkpoint; the ledger applies
the policy floors/caps with integer arithmetic and remains deterministic. A stale checkpoint blocks
new risk. Health is
`margin_equity / MM`; close-only starts at 1.25 and liquidation at 1.00. Liquidation uses a
reduce-only IOC/auction (risk infrastructure, not the later product RFQ service), then an
insurance-pool backstop; the full model, worked examples, ledger commands and failure cases are in
[`OPTIONS_MARGIN_AND_LEVERAGE.md`](./OPTIONS_MARGIN_AND_LEVERAGE.md). Portfolio/SPAN margin is a
later aggregator.

### 2.6 Expiry and settlement worker

A leader-elected `options-expiry` worker drives a replicated, idempotent sequence:

1. cutoff/close-only announcement;
2. halt and cancel open orders;
3. obtain the settlement price under the published window/quorum rule and record exact evidence;
4. determine ITM (`call: max(0, settlement − strike)`, `put: max(0, strike − settlement)`);
5. auto-exercise ITM longs and cash-settle against the clearing account;
6. post exercise/settlement fees, debit short ITM settlement from held/available (insurance covers
   any residual), release short collateral and close positions;
7. mark the contract settled and delist it.

Every step is a ledger command/decision with a deterministic key, so a restart cannot double-settle.
A missing settlement source blocks settlement and alerts; it never invents a price.

### 2.7 Market data and chain

**New contracts must not require a market-data restart.** The family supervisor registers every
contract — in Kubernetes by creating a `MarketDataRegistration` CR (etcd-backed, read through the
API server), on bare metal on the NATS discovery bus — before enabling it for trading. Each
market-data instance reconciles the registration, creates the symbol runtime, subscribes to its
feed prefix/stream range, exposes its WebSocket streams and (if it wins the per-symbol history
Lease) creates the TDengine child tables and bar writer. The service acknowledges `ready` after
the first reset snapshot and a history-writer Lease; the supervisor only then enables the
ledger/BFF target. Retirement stops
the live feed but keeps the contract's history queryable. Static `--symbol` configuration remains
the bootstrap path. The full protocol, validation, failure model and gates are in
[`../MARKET_DATA_DISCOVERY.md`](../MARKET_DATA_DISCOVERY.md). The registration is the options
feed slice of the proposed normalized live-contract billboard
([`../CONTRACT_BILLBOARD.md`](../CONTRACT_BILLBOARD.md)); the billboard adds the common
terms/engine/ledger/risk/grouping/phase/settlement view and a monotonic revision gate while the
registration document remains the feed contract.

The option-aware schema and read model add:

- chain snapshots by underlying/expiry, sorted by strike, with BBO, last, mark, IV, Greeks, open
  interest and volume;
- per-contract streams reusing the existing WebSocket/Aeron/NATS hub;
- underlying index and settlement/expiry calendar;
- TDengine history for option trades/bars and mark/IV snapshots;
- bounded, paginated chain reads; no full-chain clone per poll.

### 2.8 BFF and terminal

The shared order BFF and terminal implement an options target and chain-aware ticket
(2026-12-09); the full target contract is:

- chain/expiry/strike/right selection, premium and payoff preview, Greeks;
- a Sell/Write mode with cash-secured or margin writing, requested/effective leverage, initial and
  maintenance margin, max contracts and post-trade health;
- Binance Options-compatible private REST (`/eapi/v1`) and user-data WebSocket (`/private/stream`)
  for account, positions, orders, trades and listenKey; public market data is served by the
  market-data service under the same `/eapi/v1` paths and `/market`/`/public` streams;
- native `/options/v1/chain`, `/options/v1/margin/quote` and `/options/v1/risk` reads for the
  chain, leverage quote and health views;
- ledger-only placement with the durable `202` handoff;
- positions, orders, exercise history, margin/health/liquidation status and expiry status;
- wallet/collateral bridge, add-margin/reduce-leverage actions and a risk panel;
- no per-client full-chain read.

The Binance-referenced UI is **chain-first**: underlying/expiry/filter strip, a two-sided call/put
chain with an ATM marker, a right-side contract and margin ticket (IM/MM/leverage/health/payoff),
and positions/orders/history tabs. The detailed layout, interactions, states and responsive rules
are in [`OPTIONS_TRADING_UI.md`](./OPTIONS_TRADING_UI.md); the interactive prototype is
[`options-terminal-wireframe.html`](./options-terminal-wireframe.html).

### 2.9 Projection, backup and observability

PostgreSQL remains an asynchronous projection for history/reconciliation, never the hot-path
authority. Engine and options ledger keep their own WAL/snapshot/backup digests. The mark travel
path is: `options-pricer` `MarkView` (1 s) → NATS `<prefix>.mark.<underlying>` and HTTP
`/v1/mark/{underlying}` → `market_data_system` maps each contract to its discovered symbol, merges
the live BBO and publishes `<underlying>@optionMarkPrice`/`!index@arr` → the terminal header/chart
subscribe. The BFF `/options/v1/mark` is a one-shot fallback for non-terminal clients: it caches the
pricer mark for 750 ms and reads the replicated ledger mark only when the pricer has no entry, so
normal terminal use is push-only and receives frames only when the mark data changes.
Metrics cover
mark/IV freshness, surface fit failures, initial/maintenance margin, leverage/health, margin calls,
expiry phases, settlement discrepancies and outbox lag. The options ledger also exposes
snapshot/COW timings (`options_snapshot_*`, `options_apply_cow_*`); its history/console pages
(`orders_page`, `pending_outbox`, `liquidations:<user>`, `settlements:<user>`, `accounts_page`) read
derived indexes rather than scanning and sorting the full state.

---

## 3. Data model

### 3.1 Contract terms

```text
OptionContract {
  contract_id, underlying_id, quote_asset, settlement_asset, premium_asset,
  expiry_ts, last_trade_ts, settlement_ts,
  strike, right (Call|Put), exercise_style, settlement_style,
  contract_multiplier, price_tick, quantity_lot, min_order, max_order,
  auto_exercise_rule, price_band, max_position, max_exercise,
  fee_schedule_id, margin_policy_id,
  status (Draft|Listed|Trading|CloseOnly|ExpiryHalt|Settling|Settled|Delisted),
  created_seq, updated_seq
}
```

### 3.2 Options-ledger state

```text
OptionAccount(user, asset) -> available / held
OptionPosition(user, contract) -> long/short, contracts, premium cost basis,
                                  mark, unrealized/realized PnL, collateral hold,
                                  margin mode, requested/effective leverage,
                                  im_per_contract, mm_per_contract, health, risk_epoch
OptionMarginAccount(user, underlying, asset) -> margin_tier, im_total, mm_total, margin_equity,
                                          health, free_margin
OptionRiskCheckpoint(underlying, epoch, marks[contract], ts)
OptionInsurancePool(asset) -> balance
OptionHold(user, asset, contract/order) -> remaining
OptionIntent / OptionOutbox -> submit/cancel/amend, engine_sequence, contract_id, state
OptionExercise(contract, user, contracts, decision_id, settlement_price, state)
OptionSettlement(contract, epoch, price, evidence, exercise/settlement batch)
OptionRiskDecision(decision_id, account/position_seq, mark/IV/Greeks/epoch, action)
```

Invariants: every asset's postings sum to zero; premium/collateral and holds are non-negative;
positions reconcile with orders/fills; every short position has a current IM/MM and a valid risk
epoch; exercise/settlement batches are idempotent and complete; a settled contract cannot receive
new risk; a liquidation/settlement shortfall is covered by the insurance pool, never a negative
user balance.

### 3.3 Read models

```text
OptionChainSnapshot(underlying, expiry) -> strikes/rights, BBO, last, mark, IV, Greeks, OI, volume
OptionVolSurface(underlying, expiry) -> strike/right IVs and fit diagnostics
OptionMarkView(contract) -> mark, IV, Greeks, underlying, timestamp, staleness
OptionMarginView(user, underlying) -> free margin, IM/MM, health, effective leverage, positions
OptionLiquidationView(user, underlying) -> health, stress loss, indicative price/auction state
OptionExpiryCalendar -> cutoff, halt, settlement, delisting
```

---

## 4. Lifecycle flows

### 4.1 Place, fill and cancel

1. BFF validates user/contract and submits `PlaceOptionIntent`.
2. A buy reserves the premium and fees; a sell/write reserves stress-based initial margin from free
   margin (cash-secured puts reserve the strike notional), then writes the intent + outbox.
3. Dispatcher claims the outbox, submits the engine batch and binds the engine sequence.
4. Ingestor reads ordered fills, applies `ApplyOptionEvents`; premium and positions settle atomically.
5. Cancel/amend follows the same outbox; a terminal event releases the remaining hold; amend confirms
   its delta only after the engine event.

### 4.2 Pricing and mark

1. Pricer consumes underlying/index and quotes, builds the surface and computes marks/Greeks.
2. It publishes the latest view over NATS and serves an HTTP fallback.
3. Market data builds chain snapshots and WS streams from the view and engine feed.
4. Ledger decisions that need a mark carry `(decision_id, mark_epoch, mark, evidence)`; a stale epoch
   is rejected and recomputed. Marks are not replicated tick streams.

### 4.3 Expiry and cash settlement

The expiry worker follows §2.6. The settlement record is immutable and replayable; the clearing
account makes cash settlement zero-sum without bilateral assignment pairing. A restart after any
step continues from the last committed phase; the final state is idempotent.

### 4.4 Margin call and risk close

The risk worker recomputes mark-to-market margin and health from the latest replicated checkpoint,
scans positions in bounded pages and records a decision. A breached account enters close-only at
health ≤ 1.25; at health ≤ 1 `options-risk` proposes a deterministic `LiquidateOptionPosition`
backstop decision. The ledger releases margin, pays from available collateral, draws the insurance
pool and records any shortfall; it never leaves a negative user balance. A missing/stale mark
blocks new risk-increasing entry and liquidation decisions, while cancels and reductions remain
allowed. Reduce-only IOC/auction before the backstop is a later risk-infrastructure refinement.
The detailed waterfall, expiry pin handling and insurance accounting are in
[`OPTIONS_MARGIN_AND_LEVERAGE.md`](./OPTIONS_MARGIN_AND_LEVERAGE.md).

### 4.5 Collateral bridge

The existing bridge pattern moves the quote asset (USD for QQQ/USD; USDT for crypto) from the spot
ledger to the options ledger (and back). Both legs are idempotent by transfer ID; the bridge
reconciles spot escrow against options liabilities.
Perp collateral is a later aggregator input, not a second options authority.

### 4.6 Listing, discovery and first trade

1. The control plane creates the immutable series and expiry record and allocates the contract,
   `symbol_id`, engine target and feed coordinates.
2. The family supervisor starts or reuses the family engine shard, applies `ConfigureSymbol` to
   each contract's engine process, and publishes the contract's registration document (symbol, feed
   prefix/base, wire version, contract metadata) on the discovery bus. It keeps heartbeating. In
   family-supervisor mode the new contract is a child process on every pod in the 3-pod shard; only
   that child is initialized, while the other contracts keep serving.
3. Every market-data instance validates the document, adds the symbol runtime, subscribes to the
   feed and publishes `ready` once the reset snapshot is accepted and a history writer owns the
   per-symbol Lease. A read-only instance reports `history_ready: false`.
4. The supervisor waits for a `ready` with `history_ready: true` within a bounded timeout, then
   enables the target in the options ledger/BFF. A timeout leaves the contract disabled and raises an alert; it never starts
   trading with no market-data capture.
5. Orders flow through the normal intent/outbox path. Trades, depth, BBO and bars stream from the
   first fill without a market-data restart.
6. At expiry/settlement the supervisor publishes `retire`, waits for the live feed to drain, and
   stops the engine; TDengine history and the chain's settled record remain queryable.

If an operator explicitly overrides the ready gate, the service starts at the first observed frame
and records a history-start boundary; it does not fabricate earlier data.

---

## 5. APIs and read paths

- Options ledger gRPC: `PlaceOptionIntent`, `CancelOptionIntent`, `AmendOptionIntent`,
  `ApplyOptionEvents`, `SettleExpiryBatch`, `TriggerExercise`, `GetOptionAccount`,
  `GetOptionPositions`, `GetOptionOrder`, `GetExpiryStatus`, `ClaimOutbox`,
  `SetOptionRiskPolicy`, `SetOptionRiskCheckpoint`, `QuoteOptionMargin`, `AdjustOptionMargin`,
  `LiquidateOptionPosition`, `FundOptionInsurance`.
- Match engine: unchanged for V1; one single-symbol engine process/Raft group per contract,
  placed either in a dedicated shard or in a 3-pod supervisor family shard that reuses the existing
  `match_supervisor`/`processes.json` path. The family supervisor/control plane owns lifecycle, IDs,
  ports, Raft-ID ranges and membership; the BFF maps `contract_id` to the engine member set and
  follows the contract leader. A multi-book group is deferred
  ([grouping note](./OPTIONS_ENGINE_GROUPING.md)).
- BFF HTTP: Binance-compatible private `/eapi/v1` (marginAccount, position, order, open/history,
  userTrades, commission, exerciseRecord, listenKey) plus native `/options/v1` chain, margin quote
  and risk reads; a ledger-only placement returns HTTP `200` with the Binance-shaped order and adds
  the internal `intentId`/`202` intent status URL for native follow-up. Public `/eapi/v1` market
  data and the `/market`/`/public` streams are served by the market-data service.
- Control plane: `OptionUnderlying`, `OptionSeries`, `OptionExpiry`, `OptionsRiskPolicy` CRDs and
  manager/API views.

The complete endpoint map, authentication/signature rules, request/response schemas, WebSocket
streams, user-data events, error codes, rate limits and compatibility deviations are in
[`OPTIONS_BINANCE_API.md`](./OPTIONS_BINANCE_API.md).

All read paths obey the #43b discipline: bounded pages, explicit cursors and no full-chain clone.

---

## 6. Failure, recovery and release boundaries

| Failure | Behaviour |
|---|---|
| Engine voter/leader loss | Existing Raft recovery; the ledger outbox retries idempotent writes. |
| Options ledger voter/leader loss | Ledger quorum continues; dispatcher leases and idempotent keys prevent duplicate binds/settlements. |
| Duplicate fill / replay | `(target, log_index, ordinal)` dedupe; positions/premium unchanged. |
| Stale/missing mark | Risk/mark-dependent actions reject; risk-increasing entry blocks; alert. |
| Settlement source unavailable | Expiry halts/retries; no invented price; no exercise posted. |
| Expiry worker crash | Resume from the committed phase; every phase is keyed and idempotent. |
| Bridge partial failure | Durable transfer table + reconciliation; one leg retries without double credit. |
| Projection lag | Trading continues; projector catches up; lag/last-checkpoint alerts. |
| Contract/listing change | Immutable contract row; a changed deliverable gets a new contract ID. |
| Market-data discovery missed | Heartbeats + periodic probe recover the registration; a new contract's target stays disabled until `ready`; existing contracts keep trading. |
| Duplicate/conflicting registration | The second document is quarantined with a reason; no partial symbol runtime or feed switch; alert. |
| Market-data restart | Probe/heartbeat rebuilds the symbol set; history writer Lease re-elected; the engine reset snapshot repairs depth; bars replay from the spool. |
| Contract retirement | Live feed stops after drain; history remains queryable; a re-list uses a new contract ID/generation. |
| Stale/missing risk checkpoint | New short/margin-increasing orders reject with `risk_stale`; paid-in-full buys, cancels and reduce-only orders remain available; alert. |
| Short liquidation unfilled | Reduce-only IOC, then auction, then backstop at the bankruptcy price; the insurance pool absorbs the shortfall; no negative user balance. |
| Expiry shortfall | Debit `held`, then `available`, then the insurance pool; record the shortfall and alert. |

The match-engine groups (one per contract) and the options ledger are **separate Raft groups and
release trains**. A wire/snapshot change requires every voter in that product group to upgrade
together; there is no mixed-version rolling upgrade. The control plane/family supervisor rolls one
pod at a time only within a compatible release.

---

## 7. Phased plan and acceptance gates

The ledger slice (phase 4) is already implemented; the remaining phases are tracked as ranked
vertical slices `#47`–`#54` in [`TODO.md`](../../TODO.md). Numbers below are the logical dependency
order, not the current working ranks.

1. **Contract model/reference data (implemented, 2026-12-09)** — `OptionUnderlying`,
   `OptionExpiry`, `OptionSeries` and `OptionsRiskPolicy` carry the contract terms; the ledger
   bootstrap loads and validates them. The operator writes the listing calendar
   (`Trading → CloseOnly → Expired → Settling → Settled → Delisted`) and the cell status mirrors
   each contract phase. Gate: create/load/settle a contract; invalid terms rejected; replay
   identical.
2. **Contract-family supervisor (S1–S5 implemented and live)** — the control plane
   resolves each `OptionSeries` to a single-symbol `TradingSymbol`/`SymbolShard` and supports both
   dedicated shards and the packed family shard; it rejects duplicate contract/target/series and
   renders the options cell/workers and bootstraps the contract/risk policy. The family shard keeps
   each contract as its own single-symbol engine/Raft group but **reuses the existing supervisor
   mode** to pack all contracts of one family into **3 supervisor pods**: each pod runs one engine
   process per contract, each contract group has one voter per pod, and `processes.json`
   adds/removes a child without a pod-template change. `maxProcessesPerPod` is 20 for production
   and 100 for the lab full-chain profile; split above it into another family shard. The supervisor
   allocates unique slots/ports/Raft-ID ranges, renders per-contract
   `TradingSymbol`/`SymbolDeployment`/`SymbolRoute`, exposes per-contract member sets to the
   BFF/dispatcher/ingestor, derives one `MarketDataRegistration` per contract, gates on the
   market-data `/ready` symbol acknowledgement and retains history per contract.
   Gate: add/remove a strike without restarting other children; all contracts survive one pod
   loss with 2/3 quorum; registration + ready ack; graceful child SIGTERM; matching smoke tests
   pass with no engine state-machine change. **S1/S2 and the risk/expiry worker supervisors are
   live; S1–S5 are implemented** and tracked in §2.2 and `TODO.md`.
3. **Market-data discovery** — register/retire protocol, dynamic symbol runtime, feed/WS catalogue,
   history child tables and writer Lease, ready ack and quarantine. Gate: add a contract without a
   restart; first trade/depth/bar captured; service restart rediscovers; retire keeps history.
4. **Options ledger** — premium/collateral accounts, positions, intents/outbox, dispatcher/ingestor.
   Gate: buy/sell premium, short collateral, partial fills, restart/retry idempotency, zero-sum.
5. **Pricing/mark/chain (implemented, 2026-12-09)** — `options-pricer`: Black-Scholes/IV/Greeks,
   stress checkpoint, surface, bounded `/v1/chain`, NATS mark view. Gate: IV round-trip,
   mark/Greek consistency, chain paging/allocation cap and the stale-risk short block are covered
   by pricing/risk unit tests and `tests/pricer.rs`.
6. **Expiry/cash settlement (implemented, 2026-12-09)** — `options-expiry`: cutoff/close-only,
   halt/cancel, source-quorum settlement price, settlement record, auto-exercise, cash postings and
   optional delisting. Gate: ITM/OTM, exact payoff, zero-sum, restart at every phase and no double
   settlement are covered by `tests/workers.rs` and the ledger settlement tests.
7. **Margin/leverage/risk (implemented, 2026-12-09)** — stress IM/MM, 5×/8× policy caps,
   quote/apply parity, mark-to-market account health, close-only at 1.25, forced close at 1.00 and
   the insurance/shortfall waterfall. `options-risk` proposes deterministic
   `LiquidateOptionPosition` decisions. Gate: stress tables, leverage caps, health 1.25/1.00,
   liquidation waterfall, expiry pin/shortfall, decision replay and zero-sum are covered by
   `tests/workers.rs`, `options_e2e` and the ledger unit tests.
8. **BFF/terminal/control plane** — the options BFF, native `/options/v1`, the Binance-compatible
   `/eapi/v1` **REST** surface and the chain-first terminal (#52a–#52c) are implemented
   (2026-12-09; strategy/IV UI-4 2026-12-15); the signed REST smoke suite,
   rejected-amend hold conservation, the 500-strike long-task check and the live QQQ/USD
   walkthrough pass. The private `/private/stream` user-data WS and the public `/market`/`/public`
   stream aliases are also implemented. Gate: end-to-end demo, SDK smoke, operator listing/expiry,
   backup/restore drill.
9. **Later** — portfolio-margin aggregator, RFQ/block, combos/auctions, American/physical if needed.

---

## 8. Open decisions before implementation

1. **Contract unit/multiplier and strike spacing** for the QQQ/USD V1 series: 100 shares per
   contract, strike interval and tick/lot.
2. **Listing cadence and expiry cycle** (daily/weekly/monthly; number of strikes per expiry).
3. **Settlement index** — exact sources, quorum, observation window and fallback; publish the rule.
4. **Fee schedule** — premium maker/taker, exercise and settlement fees; fee asset and rounding.
5. **Margin and leverage parameters** — stress ranges, IM/MM floors and buffers, 5×/8× caps,
   account-level vs isolated margin, liquidation IOC/auction/backstop and insurance funding.
6. **Options-ledger sharding** — one per underlying first; user-range cells later; cell-map contract.
7. **Market-maker program** — quoting obligations, protections, rebates and mass-cancel policy.
8. **Cross-product collateral** — aggregator inputs and priority between spot, perp and options.
9. **Regulatory/product eligibility** — jurisdiction and KYC remain with the user-management work.
10. **Pricing model details** — forward/rate/dividend inputs, surface fit and arbitrage checks.
11. **Engine packing** — the family supervisor reuses the existing supervisor mode in a **family
    shard**: 3 pods, one single-symbol engine process per contract per pod, every contract group
    replicated 3×. This is process packing, not a multi-book engine; it requires no matching-state
    change. S1/S2 are implemented and live; dedicated shards remain the compatibility path. Open
    parameters: `maxProcessesPerPod` (production 20 conservative; lab full-chain profile 100,
    validator ceiling 128), voter count (3 lab / 4 production), chain split threshold, member-set
    routing vs an optional family gateway, and target-cardinality limits in the BFF. The deferred
    multi-book alternative and its E1–E6 trigger are in [`OPTIONS_ENGINE_GROUPING.md`](./OPTIONS_ENGINE_GROUPING.md); it is a
    separate, larger matching-state project and not part of this design.
12. **Discovery transport and ready quorum** — NATS announcements with a probe (recommended) or a
    Kubernetes CR watch; whether a contract needs one `ready` ack or all market-data replicas.
13. **Dynamic history writer** — the global terminal service or a per-symbol fast service owns the
    new contract's TDengine writer; the per-symbol Lease makes either safe.
14. **Pre-discovery backfill** — whether a late subscriber can replay trades from the engine event
    log; not required if the register-before-trading gate is enforced.

---

## 9. References

- [`OPTIONS_SYSTEM_SURVEY.md`](./OPTIONS_SYSTEM_SURVEY.md) — condensed market/feature survey,
  design principles and outcomes of O1–O12.
- [`../SHARED_COMPONENTS.md`](../SHARED_COMPONENTS.md) — shared platform components.
- [`../perp/PERPETUAL_DESIGN.md`](../perp/PERPETUAL_DESIGN.md),
  [`../perp/LIQUIDATION_AND_FUNDING.md`](../perp/LIQUIDATION_AND_FUNDING.md) — separate-ledger,
  mark, risk, outbox and settlement patterns.
- [`../spot/IN_MEMORY_ASSET_MANAGEMENT.md`](../spot/IN_MEMORY_ASSET_MANAGEMENT.md),
  [`../spot/FEE_DEDUCTION.md`](../spot/FEE_DEDUCTION.md) — ledger, holds and fee semantics.
- [`../ORDER_TYPES_V11.md`](../ORDER_TYPES_V11.md), [`../MATCH_RESULTS.md`](../MATCH_RESULTS.md) —
  matching and event contracts.
- [`OPTIONS_BINANCE_API.md`](./OPTIONS_BINANCE_API.md) — Binance-compatible `/eapi/v1` REST,
  `/market`/`/public`/`/private` WebSocket streams, auth, errors, rate limits and native extensions.
- [`OPTIONS_MARGIN_AND_LEVERAGE.md`](./OPTIONS_MARGIN_AND_LEVERAGE.md) — writer margin modes,
  stress IM/MM, leverage caps, worked examples, liquidation/insurance and ledger commands.
- [`../MARKET_DATA_DISCOVERY.md`](../MARKET_DATA_DISCOVERY.md) — dynamic new-engine/contract
  registration, symbol runtime, history writer and ready gate.
- [`../MARKET_DATA_PLAN.md`](../MARKET_DATA_PLAN.md),
  [`../MARKET_DATA_WEBSOCKET.md`](../MARKET_DATA_WEBSOCKET.md),
  [`../HISTORICAL_BARS.md`](../HISTORICAL_BARS.md) — market-data and history reuse.
- [`../KUBERNETES_CONTROL_PLANE.md`](../KUBERNETES_CONTROL_PLANE.md) — CRDs, renderer and operator.
