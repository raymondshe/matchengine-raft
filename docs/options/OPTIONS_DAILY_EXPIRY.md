# Daily options expiry and next-date chain automation

**Status:** implemented, 2026-12-11 (D0–D4, R0–R4). This document describes the daily-expiry
workflow on top of the existing options V1 stack. It deliberately adds **no new Kubernetes
Deployment, StatefulSet, CronJob or CRD** for normal operation. The daily planner runs inside the
existing Lease-elected `match-operator`; the existing supervisor shard, options ledger, pricer,
worker supervisors, BFF, dispatcher and ingestor pick up the generated contracts from mounted config
files. The engine supervisor, pricer, worker supervisor, ledger bootstrap and target-file loaders
all reload without a rollout (§9).

**Decision in one paragraph.** Extend the existing `OptionLedgerService` with a `listing` policy;
run a deterministic planner inside the existing Lease-elected `match-operator`; materialize the
date through the existing `OptionExpiry`/`OptionSeries`/engine CRs; pack all live dates into one
long-lived supervisor shard; use deterministic contract IDs; and hot-reload the ledger bootstrap,
BFF and dispatcher/ingestor loaders from their mounted config files (the pricer and worker
supervisors already reload theirs). The expiry worker
continues to settle and delist. The replicated ledger removes closed execution state and bounds
terminal history with deterministic caps, so daily contracts do not grow memory or snapshots
without limit. No new Deployment, StatefulSet, CronJob, CRD or per-date shard is introduced.

**Related documents:** [`OPTIONS_SYSTEM_DESIGN.md`](./OPTIONS_SYSTEM_DESIGN.md) (§2.2 family
supervisor, §4.6 listing/discovery), [`OPTIONS_ENGINE_GROUPING.md`](./OPTIONS_ENGINE_GROUPING.md)
(§3.3 daily rotation), [`OPTIONS_MARGIN_AND_LEVERAGE.md`](./OPTIONS_MARGIN_AND_LEVERAGE.md)
(settlement/insurance waterfall), [`../MARKET_DATA_DISCOVERY.md`](../MARKET_DATA_DISCOVERY.md)
(feed registration), [`../CONTRACT_BILLBOARD.md`](../CONTRACT_BILLBOARD.md) (future normalized
contract view), [`../ETCD_STORAGE.md`](../ETCD_STORAGE.md) (current CRD keyspace).

---

## 1. Goals and non-goals

### Goals

1. A single existing `OptionLedgerService` cell carries a listing policy (cadence, session times,
   strike ladder, contract template, settlement sources, capacity, retention).
2. The existing operator materializes, in dependency order, every date's:
   `OptionExpiry`, `OptionSeries`, `TradingSymbol`, `SymbolDeployment`, `SymbolRoute`, options-ledger
   contract binding, market-data registration, worker children and BFF/chain target.
3. The existing expiry worker settles each date with the existing source-quorum, paged
   `SettleExpiryBatch`, auto-exercise and delist path. No new settlement service.
4. Daily rotation changes `processes.json`, `workers.json`, the ledger contract file and the
   dynamic target files only. Existing engine children, ledger voters, worker supervisors,
   pricer, BFF and dispatcher/ingestor keep running; no pod is created or restarted for a new date.
5. The planner is deterministic and idempotent: a crashed operator, a leader change or a repeated
   reconcile produces the same objects and never reallocates a live contract's identity.
6. The chain is fail-closed: a date does not become tradeable until every contract is ready; an
   unsettled date is never reported as settled; a missing mark blocks new risk and a missing
   settlement source blocks settlement, but neither blocks cancel/reduce.
7. Daily rotation does not leak replicated state: closed positions are removed, settled contract
   execution state is released, and settlement/decision/transfer history is bounded by
   deterministic caps (§13).

### Non-goals

- A new options product, multi-book engine or multi-underlying ledger cell. V1 keeps one options
  ledger cell and one long-lived supervisor shard per underlying.
- Intraday automatic strike addition or re-centering. V1 generates a fixed ladder at listing time.
  A manual strike addition is possible as a separate `OptionSeries`; it is not part of the daily
  loop.
- American exercise, physical settlement, combos, RFQ/auctions or portfolio margin.
- A new `LiveContract`/billboard CRD. That remains the normalized future read model; this design
  uses the existing `OptionLedgerService.status` and the existing discovery objects.
- Cross-cell options routing. One underlying is served by one options cell.

---

## 2. What already exists and is reused

| Mechanism | Existing behavior | Reused for |
|---|---|---|
| `OptionLedgerService` CR + renderer | Renders ledger StatefulSet/Services/PDB/NetworkPolicy, `contracts.json`/`risk-policy.json`, dispatcher/ingestor/bridge, per-contract or supervisor expiry/risk workers | One cell object carries the listing policy and generated bindings |
| `OptionExpiry` / `OptionSeries` CRDs | Immutable expiry and series terms; operator status phase `Trading → CloseOnly → Expired → Settling → Settled → Delisted` | The generated date and strike ladder |
| `SymbolShard` packed supervisor + `processes.json` | `match_supervisor` polls the ConfigMap every second; starts/removes one engine child per contract; existing children keep PIDs | Daily add/remove without a pod or shard per expiry |
| `SymbolDeployment` / `TradingSymbol` / `SymbolRoute` | Operator observation, `/init`, `/add-learner`, `/change-membership`, `ConfigureSymbol`, readiness | Each generated contract's engine group |
| `MarketDataRegistration` | Operator-derived per-contract registration; market data adds the symbol runtime, feed and TDengine history without a market-data restart | Each generated contract's feed |
| `options-ledger --bootstrap-contracts` | `bootstrap::apply` submits missing `ConfigureContract` commands on the leader; idempotent | Contract application; hot-reloads the file (implemented) |
| `options-pricer --contracts-file` | Already reloads the contract file on content change (`contract_reloads`) | New strikes/expiries in the chain and mark model |
| `options-expiry` / `options-risk` | Replicated phase driver, close-only/halt/cancel, source quorum, paged settlement, insurance/shortfall; worker supervisor polls `workers.json` | Settlement and risk for every date; children added/removed without a pod |
| BFF `--targets` and `/options/v1/chain` | Chain rows come from the pricer; order routing comes from the configured targets | Dynamic target file with hot reload (implemented) |
| Operator Lease/reconcile | Lease-elected single writer; CRD watches; catalog, render, status, metrics, retries | Runs the daily planner with zero new control-plane process |

The important alignment is: **the operator already owns the actuation path**. For a new
`SymbolDeployment`, `actuate_catalog` observes the pods, calls `/init`, adds learners, changes
membership and applies `ConfigureSymbol`. The daily planner only has to create the reference and
placement CRs and bindings; it does not need a new actuator.

---

## 3. Why no new pod, Deployment or CRD

A separate daily-chain controller would duplicate the operator's leader election, CRD client,
catalog, renderer, status writer, metrics, retry/backoff and RBAC. It would add a Deployment, PDB,
ServiceAccount/Role/RoleBinding, NetworkPolicy, image/release train and another Lease to operate,
and it would race the operator for catalog writes unless ownership were split. A CronJob adds a
pod per run and still needs idempotency and ownership. Neither is justified.

The design instead extends two existing objects:

- `OptionLedgerService.spec.listing` — the listing policy; the planner materializes it into the
  existing `spec.contracts` bindings and the rendered projections.
- `OrderSystem.spec.optionsDiscovery` — optional discovery of active contracts from an options
  cell for the BFF.

Both are additive fields on existing CRDs; the CRD schema already preserves unknown fields, and no
wire or snapshot version changes. The planner is a module in `k8s_control_plane` compiled into the
existing `match-operator` binary. It runs under the existing Lease and is gated by
`listing.enabled`, so every existing cell is unaffected.

### Operational footprint

| Component | Today | With daily automation | New per day? |
|---|---|---|---|
| `match-operator` | 1 existing pod | same pod, extra reconcile module | no |
| family engine shard | 3 existing pods per underlying | same 3 pods; `processes.json` add/remove | no |
| options ledger | existing voter pods | same pods; bootstrap file hot-reloads (implemented) | no |
| `options-worker-supervisor` (workers) | 1 existing pod | same pod; `workers.json` add/remove | no |
| `options-pricer` | existing pod | same pod; contract file reload | no |
| order BFF | existing pods | same pods; dynamic target file reload (implemented) | no |
| options dispatcher/ingestor | existing pods | same pods; target file reload (implemented) | no |
| market data | existing pods | same pods; discovery add/remove | no |
| new CRD | — | none | no |
| new Deployment/StatefulSet | — | none | no |

The one-time onboarding of an underlying may still create its 3-pod family shard. That cost is per
underlying, not per expiry, and it is the same shard the live QQQ chain already uses. The
no-new-pod guarantee assumes the reference `workers.mode: supervisor`; the legacy per-contract
worker mode remains a compatibility fallback and does create one Deployment per contract, so a
daily cell should use supervisor mode.

### Compatibility

- **Engine:** no binary change is required for daily rotation. `processes.json` is data; the
  existing supervisor starts/stops children.
- **Options ledger:** no wire or snapshot **shape** bump for the cleanup in §13. Hot reload uses
  the existing `ConfigureContract`/`SetRiskPolicy` commands; the existing `SetContractStatus`
  handles the pre-open/close-only/halt/delist transitions. Position removal and terminal-history
  caps change replay semantics, so every options voter must run the same release (or stop the
  group) for that upgrade; a time-based retention command is a later v3 change.
- **Pricer/BFF/dispatcher/ingestor:** the reload/file changes are additive; the current
  `--targets`/`--contracts-file` paths keep working.
- **CRDs:** additive fields only. A cell without `listing` behaves exactly as today.
- **Spot/perp:** untouched. The operator's chain module is options-only and gated by
  `listing.enabled`.
- **RBAC:** the operator role already has `get/list/watch/patch/update` on the catalog kinds.
  The chain planner additionally needs `create/delete` on the generated kinds
  (`OptionExpiry`, `OptionSeries`, `TradingSymbol`, `SymbolDeployment`, `SymbolRoute`); label
  ownership is enforced in code because Kubernetes RBAC cannot scope by label. No new
  ServiceAccount or binding is required.

---

## 4. Daily lifecycle at a glance

```text
listing (previous trading day, after close)
  └─ engine child + ledger contract + feed registration + worker child
       └─ listed (contract exists, new risk blocked)
            └─ trading (session open, all contracts ready)
                 ├─ close_only (last_trade - cutoff)
                 ├─ expired (last trade; halt + cancel)
                 └─ settling (source quorum; paged settlement)
                      └─ settled (immutable ledger record)
                           └─ delisted (retention elapsed)
                                └─ child removed, feed retired, history retained
```

### 4.1 Example: QQQ daily 0DTE

Assume QQQ is about 630 and the cell lists a daily expiry with nine strikes (ATM ± four 10-point
steps), calls and puts = 18 contracts.

| Time (America/New_York) | Event |
|---|---|
| Fri 2026-12-11 17:00 | Planner lists Monday 2026-12-14 `qqq-261214`; anchor ~630.35; strikes 590–670 |
| Mon 2026-12-14 09:30 | Session opens; Monday chain is tradeable; Tuesday `qqq-261215` is generated after Monday's close (or earlier if the cell lists two days ahead) |
| Mon 2026-12-14 15:55 | `cutoffMs = 300000`; contract enters `close_only`; new risk-increasing orders rejected |
| Mon 2026-12-14 16:00 | Last trade / expiry; `opt-expiry` halts and cancels working orders |
| Mon 2026-12-14 16:01 | Settlement window opens; official QQQ close from the configured quorum |
| Mon 2026-12-14 16:02 | Paged `SettleExpiryBatch`: ITM longs paid, shorts release margin, insurance/shortfall waterfall |
| Tue 2026-12-15 16:02 | `delistAfterMs = 24h`; contract `Delisted`; engine child removed; ledger settlement/history retained |

The planner accepts `liveExpiries` 1–32; the D4 drill reached 10. Daily date shards multiply
`strikes × 2` children per pod, so generated chains are bounded by the shard's
`packing.maxProcessesPerPod` (the live QQQ reference runs 82 children per pod with a cap of 100).
The checked-in quickstart profile keeps the historical 20-contract static weekly chain in
`quick-options-261225` (ledger settlement history retained) and enables weekly rotation with
`liveExpiries: 1`, `listingLeadTradingDays: 34`, an empty `session.openTime` and a 7-strike
(14-contract) ladder. The lead lists the next unretired weekly expiry (`qqq-270212`) from the
2026-12-24 close and the empty open gate keeps it `Trading` as soon as the operator materializes
it. With `placement.shardPerExpiry: true` the operator serializes per-date shards: it waits for the
expired generated date to drain and retire before materializing its successor, so two generated
3-pod shards never overlap on the 12 GB OrbStack lab (multiple 42-child date shards previously
exhausted guest memory). Weekly dates roll back to the prior trading day in the same week when the
configured weekday is a holiday, and dates in `spec.listing.retiredDates` do not consume a live
slot (the planner schedules the next weekly date instead).

### 4.2 Listing lead and weekends

`listingLeadTradingDays = 1` means a date is generated after the previous trading day's close.
Friday's close generates Monday; if Friday is a holiday, Thursday's close generates Monday. The
calendar resolves the local session time in the schedule timezone and stores every timestamp as
UTC epoch milliseconds. DST is handled at plan time; `16:00 America/New_York` is 20:00 UTC in
summer and 21:00 UTC in winter.

For a pure same-day 0DTE listing, set `listingLeadTradingDays = 0` and
`listingDelayMs` relative to the session open. The rest of the lifecycle is unchanged.

---

## 5. Configuration surface (no new CRD)

The `listing`, `status.chain` and `optionsDiscovery` blocks below are **proposed additive fields**;
they do not exist in today's CRDs. A cell without them renders exactly as it does now.

### 5.1 `OptionLedgerService.spec.listing`

```yaml
apiVersion: matching.io/v1
kind: OptionLedgerService
metadata:
  name: qqq-options
spec:
  # ... existing cell fields (cell, image, replicas, apiPort, spotLedger,
  # riskPolicy, contracts, workers, resources) remain unchanged ...
  listing:
    enabled: true
    dryRun: false
    cadence: daily                 # daily | weekly
    expiryWeekday: friday          # weekly only: Mon..Fri, holidays roll back
    timezone: America/New_York
    underlying: qqq                # OptionUnderlying.name
    session:
      openTime: "09:30"
      expiryTime: "16:00"
      cutoffMs: 300000
      settlementDelayMs: 60000
      delistAfterMs: 86400000
      listingLeadTradingDays: 1
      listingDelayMs: 3600000      # after the previous close
      liveExpiries: 2
    calendar:
      weekdays: [Mon, Tue, Wed, Thu, Fri]
      holidays: ["2026-12-25", "2027-01-01"]
      earlyCloses:
        - date: "2026-11-27"
          closeTime: "13:00"
    strike:
      anchor: live_index            # live_index | previous_close | fixed
      fixedAnchor: ""              # used only when anchor = fixed
      maxAnchorAgeMs: 300000
      spacing: "5"
      eachSide: 10                 # 21 strikes: ATM +/- ten steps
      minStrikes: 20               # fail closed below a 20-strike chain
      maxStrikes: 41
    contract:
      multiplier: "100"
      priceTick: "0.01"
      qtyStep: "1"
      minOrder: "1"
      maxOrder: "100"
      maxPosition: "1000"
      maxExercise: "1000"
      maxLeverage: 5
      makerFee: "0"
      takerFee: "0.0003"
      exerciseFee: "0"
      settlementFee: "0"
      priceBandBps: 500
      insurancePool: 1
      exerciseStyle: european
      settlementStyle: cash
      # TradingSymbol asset metadata for the generated symbol (defaults shown).
      baseClass: etf
      baseDecimals: 2
      quoteClass: fiat
      quoteDecimals: 2
      feeAssetPolicy: quote
      stp: cancel_resting
    settlement:
      sources:
        - "https://settlement.example/qqq/close"
        - "https://backup.example/qqq/close"
      minSources: 2
      quorumBps: 50
      maxSourceAgeMs: 300000      # close publication window, not a 5 s live-quote window
      overdueMs: 300000
    placement:
      shard: qqq-options              # generated-shard target/prefix
      templateShard: qqq-options-261225  # optional: clone this shard
      shardPerExpiry: true            # clone to qqq-options-<YYMMDD> per date
      shardMemoryRequest: "384Mi"     # optional clone request override
      firstContractId: 100000000      # per-underlying u32 range
      contractIdBlock: 4096
    retention:
      keepExpiredDays: 7
      keepDataDays: 7
```

Notes:

- `dryRun` computes and reports the next dates/strikes/conflicts without writing; it backs the
  read-only plan endpoint and the safe first enablement.
- `underlying` is the `OptionUnderlying.name` that generated expiry/series names derive from
  (`qqq-261214`). It is required when the planner is enabled; the preview endpoint also accepts
  `?underlying=` for an ad-hoc plan.
- `calendar` is data, not code: a yearly holiday/early-close update is the only recurring manual
  input. The planner does not assume a hardcoded US calendar; the list can be generated by the
  existing config pipeline.
- `sources` are copied to every generated `OptionExpiry.spec.settlementSources`. A source returns
  the **underlying** price, not an option premium, in the existing `{ "price": "...", "tsMs": ... }`
  shape.
- `settlement.fallbackPrice` (or `OptionExpiry.spec.settlementPrice`) is a lab/demo escape hatch.
  Production should require the source quorum.
- `placement.shard` is required when `listing.enabled`; it is the generated-shard prefix
  (`<target>-<YYMMDD>`). `placement.templateShard` optionally names the supervisor
  shard that is cloned; it defaults to `shard`, and lets the static chain keep its own
  date/underlying name. The template must be a packed supervisor shard in the same cell. The
  shard's `packing.maxProcessesPerPod` is the authoritative capacity; the listing policy does not
  duplicate it. With `shardPerExpiry: true` the operator clones the template to
  `<target>-<YYMMDD>` for each date; otherwise every date shares the template. The operator
  snapshots the template spec in `OptionLedgerService.status.templateShard` while the template
  shard exists, so once its own chain retires the empty `SymbolShard` is deleted without breaking
  future clones (the live shard wins while present, otherwise the snapshot is used). A missing
  template with no snapshot is reported as `shard_missing`; a full shard as `capacity_exceeded` and an
  occupied supervisor slot as `slot_conflict`. `placement.shardMemoryRequest` optionally sets the
  memory request on cloned per-expiry shards (limits stay inherited) so a smaller generated ladder
  can be admitted by the operator's aggregate-capacity preflight beside the static shard;
  `shardPerExpiry` also waits for each expired generated date to retire before materializing its
  successor, avoiding two generated per-date shards at once.
- A generated date is centered on the live index **when it is first created**, then frozen. A
  later index move does not re-center a bound date because contract ids are assigned by strike
  index; re-centering would shift ids across strikes and collide with the ledger. Add a new date
  or a new contract block to change the ladder.
- Planner bounds (fail closed, not truncation): `liveExpiries` 1–32,
  `listingLeadTradingDays` 0–60, `eachSide` ≤ 2048, `minStrikes` ≤ `maxStrikes`, and `underlying`
  must be a 1–32 character DNS label. The default `minStrikes` is 20, so an under-sized ladder is
  rejected as `strike_ladder_too_small` instead of creating a thin chain; the quickstart sets
  `minStrikes: 7` for its 14-contract lab ladder. Anchors must be positive; holiday/early-close
  dates must be real calendar dates. These caps keep a malformed CR or a preview request from
  turning the manager into a long loop. An empty `session.openTime` omits the pre-open gate
  (`open_ts: 0`); any non-empty value must be `HH:MM`.
- `retention.keepExpiredDays` bounds `spec.contracts` and the generated target files. The ledger
  keeps a separate, bounded terminal window (§13): removing a binding from `spec.contracts` does
  not delete replicated state, and the ledger never retains settled contracts forever.

### 5.2 `OptionLedgerService.status.chain`

The existing `status.listings` remains the per-contract phase view. Add one compact block; no new
CRD:

```yaml
status:
  chain:
    revision: 7
    nextListingAtMs: 1797285600000   # Monday 17:00 ET, after the close
    expiries:
      - expiry: qqq-261211
        expiryTs: 1797022800000     # Friday 16:00 ET
        contracts: 18
        ready: 18
        phase: Settled
      - expiry: qqq-261214
        expiryTs: 1797282000000     # Monday 16:00 ET
        contracts: 18
        ready: 18
        phase: Listed              # pre-open gate; Trading at Monday 09:30 ET
    readyContracts: 36
    totalContracts: 36
  conditions:
    - type: ListingReady
      status: "True"
    - type: SettlementPending
      status: "False"
```

`revision` increments when the generated set or a listing phase changes. Consumers can use it as a
cheap "chain changed" signal without a new watch object. `ready` means the listing readiness
checks passed (engine/feed/ledger/workers); it is not a statement that the contract currently
accepts new risk. The per-contract phase is authoritative for trading, close-only and settlement.

### 5.3 `OrderSystem.spec.optionsDiscovery`

The BFF currently loads `--targets` once. To avoid editing 18 `OrderSystem.spec.targets` entries per
date and rolling the BFF, add an optional discovery block:

```yaml
apiVersion: matching.io/v1
kind: OrderSystem
metadata:
  name: orders
spec:
  # ... existing static targets for spot/perp/manual options ...
  optionsDiscovery:
    - ledgerService: qqq-options
      pricerAddr: http://quick-options-pricer.match-quickstart.svc.cluster.local:24810
      marketDataAddr: http://quickstart-marketdata.match-quickstart.svc.cluster.local:24804
```

The renderer resolves the referenced cell's active contracts (phase `Listed`, `Trading`,
`CloseOnly`, `Expired`, `Settling`, plus `Settled` while settlement history is within retention;
`Delisted` is retired) and emits a separate dynamic `options-targets.json`. The BFF merges it with
the static `targets.json` by target id. The static file keeps the `config-hash` annotation; the
dynamic file is deliberately **not** part of the pod template hash, so a new contract does not roll
the Deployment.

The dynamic file uses the same `TargetSpec` shape as today's static `targets.json`:

```json
{
  "targets": [
    {
      "id": "qqq-261214-650-c",
      "label": "QQQ 2026-12-14 650 C",
      "engine": "qqq-options-qqq-261214-slot-4.match-quickstart.svc.cluster.local:21205",
      "engineId": 0,
      "product": "options",
      "engineMembers": [
        { "nodeId": 0, "addr": "qqq-options-qqq-261214-0.qqq-options-qqq-261214-headless.match-quickstart.svc.cluster.local:21205" },
        { "nodeId": 1, "addr": "qqq-options-qqq-261214-1.qqq-options-qqq-261214-headless.match-quickstart.svc.cluster.local:21205" },
        { "nodeId": 2, "addr": "qqq-options-qqq-261214-2.qqq-options-qqq-261214-headless.match-quickstart.svc.cluster.local:21205" }
      ],
      "optionsLedgerAddr": "quick-options-ledger.match-quickstart.svc.cluster.local:7400",
      "optionsContract": 185200908,
      "optionsTarget": 185200908,
      "optionsPricerAddr": "http://quick-options-pricer.match-quickstart.svc.cluster.local:24810",
      "marketDataAddr": "http://quickstart-marketdata.match-quickstart.svc.cluster.local:24804",
      "marketDataSymbol": "qqq-261214-650-c",
      "optionsUnderlying": "QQQ"
    }
  ]
}
```

`optionsTarget` must equal the replicated contract's target id (the same value as
`OptionContractBinding.target`); leaving it unset makes the current renderer default to `1`, which
the ledger rejects for a contract whose target is different. `engineId` is **not** the contract id:
it is the BFF's initial Raft leader hint for the `engine` address, so use any member ordinal (`0`
in the example; the `TargetSpec` default is `1`). The deterministic contract id appears in
`optionsContract`/`optionsTarget`.

This is also the natural place to stop duplicating 18 options targets in the BFF config. A manual
cell can keep explicit `spec.targets`; a discovery cell does not need them.

### 5.4 One resolved contract set, several rendered projections

The operator resolves `OptionLedgerService.spec.contracts` once and renders:

- `<cell>-bootstrap/contracts.json` — the ledger `BootstrapContract` array in camelCase
  (`contract`, `target`, `symbolId`, `underlying`, `quote`, `contractMultiplier`, `strike`,
  `right`, `expiryTs`, `lastTradeTs`, `settlementTs`, terms and fees);
- `<cell>-bootstrap/risk-policy.json` — the ledger `OptionRiskPolicy` shape;
- the pricer's contract/risk-policy projection (the pricer file uses numeric underlying id and
  multiplier, so it cannot share the ledger file byte-for-byte);
- `options-targets.json` for the BFF (via `OrderSystem.spec.optionsDiscovery`);
- one `MarketDataRegistration` per contract;
- the worker supervisor `workers.json` for expiry/risk.

The dispatcher and ingestor read the mounted, reloadable target file
(`--targets /etc/options/targets.json`); the renderer emits `<cell>-targets` from the same resolved
set and the workers reconcile it on a content hash (§9.5). The repeated `--engine`/`--ingest`
arguments remain the static fallback. Generated entries use `engineId: 0` as the cursor namespace,
while the replicated `target`/`contract` ids carry routing identity.

The quickstart currently duplicates the QQQ list in a separate pricer ConfigMap. Production should
render the pricer projection from the same resolved set so a daily date cannot drift between the
ledger, pricer and BFF.

---

## 6. Naming and identifiers

Every generated object is deterministic. A retry produces the same object; a different deliverable
requires a new series/ID, never a mutation.

| Object | Rule | Example |
|---|---|---|
| `OptionExpiry.name` | `<underlying>-<YYMMDD>` using the exchange trading date | `qqq-261214` |
| `OptionSeries.name` | `<expiry>-<strike>-<c|p>` | `qqq-261214-650-c` |
| `TradingSymbol.name` | same as the series | `qqq-261214-650-c` |
| display symbol | `QQQ-YYMMDD-<strike>-C/P` | `QQQ-261214-650-C` |
| `contract_id` | `firstContractId + dayIndex * block + strikeIndex * 2 + rightBit` | `185200908` |
| `target` | `contract_id` | `185200908` |
| `OptionContractBinding.engineId` | `0` (dispatcher/ingestor cursor namespace; `target` is unique) | `0` |
| BFF `TargetSpec.optionsTarget` | `contract_id` | `185200908` |
| BFF `TargetSpec.engineId` | initial Raft leader hint (`0`), not the contract id | `0` |
| `symbol_id` | `contract_id` | `185200908` |
| `SymbolDeployment.raftIdOffset` | `0` for a fresh contract group; the group uses pod ordinals `0..replicas-1` | `0` |

Where:

- `dayIndex` is the number of days since 1970-01-01 for the exchange trading date in the schedule
  timezone (for US equity sessions this is the same UTC date as the 16:00 ET expiry).
- `strikeIndex` is the 0-based position in the sorted generated strike ladder.
- `rightBit` is `0` for call and `1` for put.
- `block = 4096`, which allows up to 2,048 strikes per right per date and leaves the rest of the
  `u32` range for future dates. The validator rejects a ladder that would overflow.
- `firstContractId` is unique per underlying (for example QQQ `100_000_000`, SPY `200_000_000`).
  It is a one-line configuration value, not a runtime allocator.

Worked example for 2026-12-14, 650 call, ladder 590..670 step 10:

```text
dayIndex      = 20801
first         = 100000000
base          = 100000000 + 20801 * 4096 = 185200896
strikeIndex   = 6                         # 590,600,610,620,630,640,650,...
rightBit      = 0                         # call
contract_id   = 185200896 + 6*2 + 0 = 185200908
650 put       = 185200909
```

Why this shape:

- no shared counter, no allocator CR, no status write to allocate;
- a crash/retry re-derives the same ID;
- different dates/underlyings cannot collide within the configured ranges;
- `target` and `symbol_id` share the contract id, so the ledger, engine symbol and contract terms
  cannot drift. `OptionContractBinding.engineId` and the BFF `TargetSpec.engineId` are both `0`
  (a valid member ordinal / cursor namespace, not the contract id); `optionsTarget` carries the
  replicated target id, and the cursor key `(target, 0)` stays unique per contract;
- a contract ID is never reused. If a date must be re-listed with different terms, use a new
  series name/ID block/generation; do not mutate the old series.

Validation must reject:

- a computed `contract_id` that collides with an existing contract with different terms;
- a `target` that collides with another active contract;
- a `symbol_id` that collides with another `TradingSymbol`;
- a ladder that exceeds `contractIdBlock / 2` strikes or `maxStrikes`.

---

## 7. Planner reconcile model

The planner is a pure `plan()` plus a bounded `apply()`, run while the Lease is held. It can run
on the operator's reconcile ticker or on its own 10–30 s chain sub-ticker inside the same process;
it does not need a new goroutine-per-contract or a separate service.

### 7.1 Inputs

- the current catalog (CRD mode) or demo catalog;
- the `OptionLedgerService.spec.listing` block;
- current engine/deployment observations (leader, configured, ready);
- the options ledger status summary (contract statuses, applied seq);
- the market-data `/ready` symbol map;
- the current `SymbolShard` slot/deployment set;
- the operator's optional namespace scope (the same scope used for watches/pruning);
- the current time (injected for tests).

### 7.2 Plan outputs

For each schedule:

1. Resolve the next `liveExpiries` trading dates in the schedule timezone, skipping weekends,
   holidays and using early-close times.
2. For a date that is due and missing, resolve the anchor:
   - `live_index`: fresh pricer mark / market-data underlying price, not older than
     `maxAnchorAgeMs`;
   - `previous_close`: the last completed session close from history;
   - `fixed`: `fixedAnchor`.
   Round the anchor to the nearest `spacing`, generate `eachSide` strikes each way, sort and
   assign `strikeIndex`.
3. Emit `EnsureExpiry`, `EnsureSeries`, `EnsureSymbol`, `EnsureDeployment`, `EnsureRoute`,
   `EnsureBinding` for every missing object.
4. Emit `Wait` entries for objects that exist but are not ready.
5. Emit `Retire` for contracts whose ledger record is settled/delisted and whose retention has
   elapsed.
6. Emit conditions for a stale/missing anchor, missing shard, capacity exhaustion, partial
   readiness or an overdue settlement.

A date whose `lastTradeTs <= now` is never newly listed. If the operator was down past the
session, the date is skipped with a `ListingLate` condition rather than opening a chain with no
trading time. A date that already exists continues through its settlement/retirement path; it is
never re-opened.

### 7.3 Apply order

The dependency order is fixed:

```text
OptionExpiry
  -> TradingSymbol
  -> SymbolDeployment
  -> SymbolRoute
  -> OptionSeries (calls/puts; references the symbol/expiry)
  -> OptionLedgerService.spec.contracts (append binding)
  -> rendered bootstrap/registration/worker/target projections (next operator reconcile)
  -> engine /init + ConfigureSymbol (existing actuate_catalog)
  -> feed /ready + ledger contract + worker child
  -> operator status projection: OptionExpiry.phase = Trading (only when every contract is ready)
```

The rendered projections and the existing engine actuation may proceed in parallel; the readiness
gate waits for both. Only the CR references and the final binding are strictly ordered.

Each step is idempotent:

- `Ensure*` reads by deterministic name; if present, compares immutable fields. A mismatch is a
  hard `ChainConflict`, never an overwrite.
- `OptionLedgerService.spec.contracts` is updated as a sorted union; the update is skipped when
  the binding set is unchanged. A resourceVersion conflict retries on the next reconcile.
- The operator's existing render/apply path handles ConfigMaps, registrations, workers and
  StatefulSet/Deployment objects. The planner does not hand-write those.
- The planner caps object creates per reconcile so a date with 18–40 contracts does not block
  unrelated rollouts. If engine bootstrap load matters, add a small per-tick bootstrap budget to
  the existing `actuate_catalog` loop; the planner does not drive `/init` itself.

### 7.4 Ownership and conflicts

Every generated object carries:

```text
matching.io/options-chain: <cell name>
matching.io/options-chain-date: <YYMMDD>
```

The planner only mutates/prunes objects with its label and a matching deterministic name. A
manually authored `OptionSeries` with the same name but no label is a conflict, not a takeover.
The cell's `spec.contracts` may contain manual bindings; the planner preserves them and only
appends/prunes its own labeled series. This allows a cell to mix a manual reference chain with
daily automation during migration.

### 7.5 Atomicity and crash recovery

There is no cross-object transaction. The chain is made safe by ordering and gating:

- A partially created date is not `Trading`; it has no enabled BFF target and no new-risk path.
- A date with some series but no binding is retried; deterministic names prevent duplicates.
- A binding without a ready engine keeps the chain pending; the existing operator actuation
  converges.
- A crash after creating a series but before creating its deployment is harmless; the next
  reconcile continues.
- A crash after appending a binding but before the ledger hot-reloads is harmless; the chain waits
  for the ledger contract status.
- A leader change stops the old planner; the new Lease holder re-derives the same plan.

---

## 8. New-date chain setup sequence

```mermaid
sequenceDiagram
  autonumber
  participant O as match-operator (Lease holder)
  participant K as Kubernetes API (CRDs)
  participant S as family shard supervisor
  participant L as options ledger
  participant M as market data
  participant P as options-pricer
  participant W as worker supervisors
  participant B as order BFF / dispatcher / ingestor

  O->>O: plan(date, anchor, ladder, IDs)
  O->>K: ensure OptionExpiry
  O->>K: ensure TradingSymbol / SymbolDeployment / SymbolRoute
  O->>K: ensure OptionSeries (references symbol + expiry)
  K-->>S: processes.json ConfigMap update
  S->>S: start one child per pod; existing children untouched
  O->>S: /init, /add-learner, /change-membership (existing actuate_catalog)
  O->>S: ConfigureSymbol
  O->>K: append contract binding to OptionLedgerService
  K-->>L: contracts.json ConfigMap update
  L->>L: hot-reload file, submit missing ConfigureContract batch
  O->>K: render MarketDataRegistration
  K-->>M: discovery list sees registration
  M->>M: add symbol runtime, feed, WS, TDengine child table
  M-->>O: /ready symbol = true
  K-->>P: pricer contract projection update
  P->>P: hash-change reload; include date/strikes in chain
  K-->>W: workers.json update
  W->>W: replace the batched expiry/risk child
  K-->>B: dynamic target file update
  B->>B: merge/validate targets; new date becomes routable
  O->>O: all ready -> OptionExpiry.phase = Trading
```

### 8.1 Readiness gate

A contract is `ready` only when all of the following are observed:

1. `SymbolDeployment.spec.desiredState = Active` and `SymbolRoute.state = Active`.
2. The existing operator observation reports a leader and `configured` (`ConfigureSymbol`
   applied) for the contract's group.
3. `MarketDataRegistration` exists and the market-data `/ready` symbol entry is `true` (history
   ready is required if the cell declares a history writer).
4. The options ledger status summary contains the contract with status `Listed` or `Trading`.
5. The worker supervisor `/processes` includes `expiry-<contract>` and `risk-<contract>` (plus the
   singleton `dispatcher`, `ingestor` and `bridge` children; or the per-contract Deployments are
   Ready in compatibility mode).
6. The pricer chain includes the contract (optional but recommended; a missing pricer blocks chain
   display, not ledger operations).

A date becomes `Trading` only when every generated contract is ready and the session open time has
passed. A single failed contract keeps the whole date `Listed` with a `ListingPartial` condition.
This is deliberately all-or-nothing: a chain with a missing strike is worse than a late chain.
`listing.allowPartial: true` can be an opt-in escape hatch later; it is not in V1.

### 8.2 Pre-open gate

If `session.openTime` is configured (`HH:MM`), generated contracts start in `Listed` (new risk
blocked) and the expiry worker promotes them to `Trading` at open. The planner may create the date
after the previous close while the engine and feed warm up. If pre-market trading is desired, set
`openTime` earlier; if the venue should trade immediately after listing, leave `openTime` empty
(`""`, the planner writes `open_ts: 0`) as the quickstart does. With `openTime: ""` the optional
pre-open gate is omitted, so a newly listed/materialized chain bootstraps and projects `Trading`
immediately.

The existing `OptionContractSpec` has no open timestamp. V1 uses `openTs` on the generated
`OptionExpiry.spec` (additive, default `0` = immediate) and on `BootstrapContract` (default `0`),
and the expiry worker accepts `--open-ts`. The bootstrap sets the initial replicated
`OptionContractSpec.status` to `Listed` when `now < openTs`, otherwise `Trading`; the expiry
worker promotes `Listed` to `Trading` at open, or immediately on restart when `now >= openTs`. The
operator's `option_expiry_phase` also reports `Listed` while `now < openTs` so the CR status
agrees with the ledger. This is a small ledger/worker change, not a new service, and it does not
change the wire or snapshot shape (status is already in the contract spec).

### 8.3 Example generated objects

For the Monday 2026-12-14 650 call (the snippets are grouped by kind, not apply order):

```yaml
apiVersion: matching.io/v1
kind: OptionExpiry
metadata:
  name: qqq-261214
  labels:
    matching.io/options-chain: qqq-options
    matching.io/options-chain-date: "261214"
spec:
  openTs: 1797258600000        # 2026-12-14 09:30 ET (additive; 0 = no gate)
  expiryTs: 1797282000000      # 2026-12-14 16:00 ET
  lastTradeTs: 1797282000000
  settlementTs: 1797282060000  # 16:01 ET
  cutoffMs: 300000
  settlementDelayMs: 60000
  delistAfterMs: 86400000
  settlementSources:
    - https://settlement.example/qqq/close
    - https://backup.example/qqq/close
  minSources: 2
  quorumBps: 50
  maxSourceAgeMs: 300000       # allow the official close to be published
  autoExercise: true
---
apiVersion: matching.io/v1
kind: OptionSeries
metadata:
  name: qqq-261214-650-c
spec:
  underlying: qqq
  expiry: qqq-261214
  symbol: qqq-261214-650-c
  strike: "650"
  right: call
  multiplier: "100"
  priceTick: "0.01"
  qtyStep: "1"
  maxOrder: "100"
  maxPosition: "1000"
  maxExercise: "1000"
  maxLeverage: 5
  makerFee: "0"
  takerFee: "0.0003"
  priceBandBps: 500
  insurancePool: 1
  exerciseStyle: european
  settlementStyle: cash
  generation: 1
---
apiVersion: matching.io/v1
kind: TradingSymbol
metadata:
  name: qqq-261214-650-c
spec:
  symbolId: 185200908
  base: { code: QQQ, class: etf, decimals: 4 }
  quote: { code: USD, class: fiat, decimals: 2 }
  priceDecimals: 2
  priceTick: "0.01"
  baseLot: "1"
  feeAssetPolicy: quote
  stp: off
  owner: options-chain
  generation: 1
---
apiVersion: matching.io/v1
kind: SymbolDeployment
metadata:
  name: qqq-261214-650-c-q1
spec:
  symbolRef: qqq-261214-650-c
  generation: 1
  shardRef: qqq-options
  placement: { slot: 4, httpPort: 21205 }
  raftIdOffset: 0
  desiredState: Active
---
apiVersion: matching.io/v1
kind: SymbolRoute
metadata:
  name: qqq-261214-650-c
spec:
  symbolRef: qqq-261214-650-c
  cellRef: quickstart
  activeDeploymentRef: qqq-261214-650-c-q1
  state: Active
```

The `OptionLedgerService.spec.contracts` binding appended for the same contract:

```yaml
- contract: 185200908
  target: 185200908
  series: qqq-261214-650-c
  engineId: 0
```

---

## 9. Zero-restart pickup in existing pods

The daily loop must not roll pods. Only the engine supervisor (§9.1), the pricer (§9.3) and the
worker supervisor (§9.4) reload today. The ledger bootstrap (§9.2) and the BFF/dispatcher/ingestor
target files (§9.5) are implemented; neither adds a process or a CRD.

### 9.1 Engine shard

`match_supervisor` polls `processes.json` every second (`poll_interval_ms`), stops children whose
names disappear, and starts missing children. It terminates a removed child before starting a new
one on the same slot, and it uses the contract slug as `--instance-prefix`, so a new contract gets
a new data directory. Existing children keep their PIDs, ports and WAL/snapshot.

Required change: none for the engine; the existing supervisor path is the daily add/remove path.

### 9.2 Options ledger

The ledger applies `--bootstrap-contracts` at startup and then watches it (implemented):

- poll the mounted file's hash/mtime every ~5 s;
- on change, parse and submit one `OptionCommand::Batch` of missing `ConfigureContract` commands
  (up to the existing 128-command batch limit) when this node is leader;
- reapply a changed risk policy with idempotent `SetRiskPolicy`;
- never delete a contract when it disappears from the file;
- retry on follower/leader change; the existing `configure_contract` is idempotent and rejects a
  conflicting duplicate.

The bootstrap ConfigMap is not part of the options StatefulSet pod template, so changing it does
not roll the ledger. The mounted file updates within the kubelet sync period, and the reconciler
applies it without a restart.

### 9.3 Pricer

`options-pricer` already reloads `--contracts-file` on a content hash and increments
`contract_reloads`; the date/strikes enter `/v1/chain` and the mark model without a restart.
Required change: none, except rendering the pricer projection from the cell's resolved contracts
instead of a second hand-maintained list.

### 9.4 Worker supervisors

`options-worker-supervisor` polls `workers.json` every second, starts/stops children and restarts
failures with backoff. One supervisor pod per options cell hosts every stateless worker: one
batched `options-expiry` child (per-contract terms in `expiry-0.json`), one batched `options-risk`
child (a repeated `--contract` list) and the singleton `dispatcher`, `ingestor` and `bridge`
children. Each worker entry names its binary, so no separate Deployment per component or per
contract is needed. The operator rewrites the list when the binding set changes; no Deployment roll
and no new pod. The expiry child name carries the `expiry-0.json` fingerprint, so a new date or
changed settlement terms replace just that child. The supervisor stops/starts at most
`rolloutBatch` (default 8) changed children per reconcile tick. A cell with a very large chain can
set `spec.workers.contractsPerWorker` to shard (default `0` = one child per worker type); the
1,024-child render cap remains a pathological-config safety net, and the pod allocation scheme is
in [`OPTIONS_SYSTEM_DESIGN.md`](./OPTIONS_SYSTEM_DESIGN.md#worker-supervisors-and-pod-allocation).

### 9.5 BFF, dispatcher and ingestor

The BFF loads `--targets`, and the dispatcher/ingestor accept a mounted target file; all three
reload it on a content hash (implemented):

- BFF: merge `targets.json` (static, hashed) and `options-targets.json` (dynamic, not hashed).
  Validate the whole set before swapping; keep the old set on any error; reject duplicate ids.
  Existing orders/positions survive a target disappearing from the file.
- Dispatcher/ingestor: `--targets /etc/options/targets.json`; the file contains
  `{ target, contract, engine, engineId }` (generated `engineId` is `0`); reload starts/stops
  per-target lanes. In-flight pages finish against the old mapping; the ledger cursor is keyed by
  `(target, engineId)`, so a new target gets a fresh cursor. A removed ingestor target performs a
  bounded zero-wait drain of already-pending engine pages before its lane is dropped; the
  dispatcher terminalizes cleanup-eligible outbox records for removed targets.
- The dynamic target file is deliberately not part of the Deployment pod-template `config-hash`;
  only the static config is hashed. The operator renders `<cell>-targets`,
  `<cell>-pricer` and `<system>-options-targets` from the same resolved contract set.
- Mounting the new files is a one-time Deployment change. After that, a new date is a file update
  only; there is no per-date rollout.

### 9.6 Market data

`MarketDataRegistration` is already the per-contract discovery object. The operator creates one
per binding; the market-data discovery loop adds the symbol runtime, feed and history. Retiring a
registration removes the live feed but retains history. No market-data restart.

---

## 10. Settlement

The existing `options-expiry` worker is the phase driver; the ledger remains authoritative.

### 10.1 Settlement price

- The settlement price is the **underlying** closing/index price, not the option mark.
- Each generated `OptionExpiry` carries the schedule's `settlementSources`, `minSources`,
  `quorumBps` and `maxSourceAgeMs`.
- At `settlementTs + settlementDelayMs`, the worker fetches every source, filters stale quotes,
  applies the existing outlier/quorum median and records the price/evidence in the ledger. A
  closing-price source must either stamp `tsMs` with the publication/fetch time or use a
  `maxSourceAgeMs` that covers the publication delay; the 5 s live-quote default is too tight for
  an official close.
- A missing or stale quorum never invents a price. The worker stays `Expired`/`Settling`, retries
  on its poll interval, and the operator raises `SettlementOverdue` after
  `settlement.overdueMs`.
- The static `settlementPrice` field is for the lab/manual path only. Do not use it for a
  production daily chain.

### 10.2 Exercise and cash settlement

`SettleExpiryBatch` remains idempotent and paged (`maxPositions` per entry):

- ITM long: receives the option's intrinsic (call `max(close - strike, 0)`, put
  `max(strike - close, 0)`) × multiplier × contracts, minus the settlement fee.
- ITM short: releases margin, pays intrinsic from available collateral, then draws the insurance
  pool; any remainder is a recorded shortfall. The user balance never goes negative.
- OTM: zero intrinsic; the short's margin is released.
- A settlement record is immutable per `(contract, user)`; a restart resumes from the replicated
  cursor and never double-pays.
- The contract must have no non-terminal orders before settlement starts. `Settling` refuses new
  orders (even reduce-only), and forced liquidation is refused from `Settling` onward, so no
  order or liquidation can race the settlement pages.
- The expiry worker sets `Settled` only after every position is settled; the operator projects
  `Settled` only when the ledger record exists.

### 10.3 Delist and retirement

After `delistAfterMs` past settlement, the worker sets `Delisted`. The planner then:

1. Verifies the immutable settlement record exists.
2. Verifies no open orders/positions/outbox records remain for the contract.
3. Removes the contract from the active target projections (BFF/chain/worker supervisors).
4. Removes the `SymbolDeployment`/`SymbolRoute` after the retention window; the supervisor stops
   the child and keeps the data directory until `keepDataDays`.
5. Retires the `MarketDataRegistration`; TDengine history and the ledger settlement remain
   queryable.
6. Keeps the contract/settlement in the ledger for the bounded terminal window (§13); the
   execution state is removed at settlement/delist and the history is capped by a deterministic
   terminal ring. Removing a binding is a discovery/UI operation, not a state deletion.

The operator's retirement sweep is catalog-driven, not binding-driven. It discovers generated dates
from `matching.io/options-chain`/`matching.io/options-chain-date` labels on `OptionExpiry`,
`OptionSeries`, `TradingSymbol`, `SymbolDeployment`, `SymbolRoute` and `SymbolShard`, and also
discovers manifest-owned/unlabeled dates from `OptionSeries` for the service's listing underlying
whose `OptionExpiry` exists; catalog references then expand into symbols, deployments, routes,
shards, contract bindings and targets. A date whose bindings were already removed by a manifest
re-apply or a manual symbol shutdown is therefore still swept once its ledger contracts are
terminal: `Delisted`, `Settled` after `settlementTs + settlementDelayMs + delistAfterMs` (a
settled ledger contract has no open orders and every position is settled; only retained
settlement history remains, including legacy chains with `delistAfterMs: 0`), or archived by the
terminal ring after a calendar `Delisted`; `settlementTs + settlementDelayMs + keepExpiredDays`
must also have elapsed. The manager's CRD store preserves existing metadata labels/annotations on
spec updates so a lifecycle action never strips these labels.

**Administrative chain close.** `POST /api/v1/option-ledger-services/{name}/chains/{date}/close`
with `{"confirm":"<date>"}` (and optional `"settlementPrice":"<positive decimal>"`) closes a
generated date explicitly through the manager (date accepts `YYMMDD`, `YYYY-MM-DD`, or the expiry
name). The manager adds the date suffix to `spec.listing.retiredDates`, sets `adminClose` (and any
explicit `adminClosePrice`) on the date's `OptionExpiry`, and disables its `SymbolRoute`s
immediately so no new order reaches the engine, while keeping the date's binding and deployment
until the ledger is closed. The expiry worker sees `adminClose`, submits the replicated
`OptionCommand::AdminCloseContract` command and:
- force-expires every working order, releasing its premium/margin hold and retiring outbox/leases;
- settles every open position at the explicit `settlementPrice`/fallback, or at the fresh
  replicated risk-checkpoint underlying price when no static price is configured, releasing short
  margin and drawing the insurance pool/shortfall waterfall;
- records one immutable settlement per contract/user and marks the contract `Delisted`.

A missing/stale checkpoint blocks without inventing a price; an already-delisted/missing contract
is an idempotent no-op. The operator waits for the ledger status summary to report every contract
`Delisted` (or archived by the terminal ring) before it removes the date's bindings, disables its
deployments, runs the drain/verify grace, and deletes generated CRs and the per-date shard. Dates
in `retiredDates` are treated as administratively closed even when `listing.enabled=false`,
`paused=true` or `dryRun=true`; an older/orphaned date with no generated `OptionExpiry` keeps the
direct binding/route cleanup path. `retiredDates` prevents rematerialization and ledger
settlement history is still retained. A manager spec update that strips labels is avoided by
preserving CR metadata.

Retirement is staged and idempotent:

1. **Pause and drain** — after the ledger reports every contract terminal (`Delisted`, or
   `Settled` with settlement complete and the configured post-settlement delay elapsed), remove the
   date's bindings from `OptionLedgerService.spec.contracts` (which drops dispatcher/ingestor
   targets, expiry/risk worker children, BFF targets and the pricer projection on the next
   render), set its `SymbolRoute`s and `SymbolDeployment`s to `Disabled`. The engine supervisor
   sends SIGTERM to the removed child (or Kubernetes terminates an empty per-date StatefulSet
   through the supervisor's SIGTERM drain). The worker supervisor stops removed/changed children
   with SIGTERM and a 30 s drain window; the ingestor drains bounded pending pages for a removed
   target before dropping its lane; the dispatcher terminalizes cleanup-eligible outbox records
   even after a target is removed.
2. **Verify** — after a 60 s kubelet/ConfigMap/reload grace (the operator reconciles every 2 s
   while a retirement is pending), verify the live worker config no longer carries the retired
   contracts, the dispatcher/ingestor and BFF target ConfigMaps no longer contain the retired
   targets, the `MarketDataRegistration` objects for the contracts are gone, the worker
   supervisor has no stale/retired child, and the shard supervisor's `/processes` reports no
   retired engine child. A date whose drain cannot be confirmed remains paused and is retried; no
   generated CR is deleted early.
3. **Delete** — record the date in the service's additive
   `spec.listing.retiredDates` list (the planner suppresses retired dates so a clock race or an
   administratively closed pre-expiry chain cannot be rematerialized), delete the generated
   deployment/route/series/symbol/expiry CRs and the per-date shard once its last deployment is
   gone. Once the template spec is captured in `OptionLedgerService.status.templateShard`, an empty
   per-expiry template shard is deleted too; it is retained only while deployments still reference
   it or before the snapshot exists.
   The ledger settlement history is untouched, `LiveContract` entries are tombstoned through the
   normal read-model prune, and the shard's PVCs then follow `--retention-seconds`.

The ledger has no operator-visible state-deletion command by design; terminal pruning remains
deterministic state cleanup inside existing commands. `AdminCloseContract` releases execution
state, holds and margins and leaves the terminal contract/settlement history bounded by the
caps in §13. Archive per-user settlement history before the cap if audit needs it beyond the
retained window.

### 10.4 Ledger-aware phase projection

The operator's `option_expiry_phase` is calendar-only, so `ledger_aware_phase` wraps it with the
replicated ledger status (implemented):

- `Trading` / `CloseOnly` / `Expired` follow the calendar, but never regress a ledger phase that is
  further along.
- `Settling` while the calendar is past expiry and the ledger has no settlement record.
- `Settled` only when the ledger summary/`settlement:<contract>` record reports done.
- `Delisted` only when the ledger status is `Delisted` (or the retention/delist condition is met
  and the settlement record is final).
- A calendar `Settled` with no ledger record becomes `Settling` plus `SettlementOverdue` after the
  configured window **only while the contract is not yet delisted/archived**. Once the CR is
  `Delisted` and its retention has elapsed, a missing ledger contract/settlement means the terminal
  ring archived it; project `Delisted`/archived, never regress to `Settling`.
- The dynamic `options-targets.json` projection uses the ledger-aware `LiveContract` phase to
  decide retirement: a calendar-delisted date whose ledger contract is still
  `ExpiryHalt`/`Settling`/`Settled` stays in the BFF catalog (so historical position, order and
  settlement metadata resolves and the expiry worker keeps its binding) and is omitted only when
  the LiveContract reports `Delisted` (or no LiveContract exists and the calendar is `Delisted`).
- Planner binding recovery keeps every generated binding whose `OptionSeries`/`TradingSymbol`
  objects still have an active deployment, including dates whose calendar phase is already
  `Settled`/`Delisted`. A declarative re-apply that resets `OptionLedgerService.spec.contracts`
  therefore cannot orphan an unsettled old date's expiry worker; generated objects are deleted
  only by the ledger-gated retirement path.
- Ledger-side safety net: the dispatcher's target-filtered outbox claim also includes contracts
  that are halted/settling/settled/delisted or past `last_trade_ts`, and it terminalizes those
  records without an engine write (`CancelOptionOrder`/`RejectOptionOrder`/`ExpireOptionOrder`)
  so a removed target cannot strand orders, holds or pending cancels. `options-expiry` also
  discovers near/past-expiry contracts from the ledger contract catalog when they are missing
  from its rendered config, reusing the first configured contract's timing and settlement
  sources.

The operator can reach the options ledger status listener in-cluster; use
`/console/api/summary` (contract statuses) and `/console/api/lookup?key=settlement:<id>` (immutable
record) with one summary request per ledger per reconcile and one lookup per expired contract. If
the summary payload becomes too large for a daily chain, add a compact `chain` lookup/endpoint on
the same existing status listener; no new process is needed.

The risk-checkpoint writer filters marks to retained, active contracts. A mark for a contract
already pruned by §13 is ignored (counted via `options_ignored_marks`, not fatal), so a lagging
pricer projection cannot block every new short in the underlying.

---

## 11. Capacity and placement

### 11.1 One long-lived shard per underlying

V1 supports two packing policies. The default keeps one packed supervisor shard per underlying, for
example `qqq-options` with 3 pods. Every contract is one child process per pod; each contract's Raft
group has one voter on each pod. The shard is a host and a port/slot allocator.

For a daily chain with a liquid ladder, set `placement.shardPerExpiry: true`. The operator clones
the placement shard template to `<target>-<YYMMDD>` for each generated date, gives the
clone a unique NATS subject prefix and stream range, and places that date's ladder in it. Each
expiry chain then gets its own 3-pod supervisor set and child budget instead of sharing capacity
with every other date. The generated `SymbolDeployment` records the clone name as `shardRef`; no
new CRD or multi-book engine is introduced. A template shard whose own date has retired is
snapshotted into `OptionLedgerService.status.templateShard` and deleted once no deployment
references it, so later clones still have their pod template without leaking a reserved shard into
the engine catalog and UI.

Renaming a long-lived static shard to the date/underlying convention would normally recreate its
StatefulSet and PVCs and discard every per-contract engine log. `SymbolShard.spec.workloadName`
pins the previous Kubernetes workload name instead: the catalog name becomes
`quick-options-261225`, while the StatefulSet, headless/slot Services, pod DNS and
`data-quick-options-N` PVCs stay exactly as they were. The operator, manager API, renderer,
reconcile plans and backups all use the pinned workload name for DNS/label lookups; only catalog
references (`shardRef`, `templateShard`) use the new name. Every other shard defaults to its
catalog name. Generated date shards never inherit the template's pinned workload name.

Retirement also deletes the date's generated `TradingSymbol` CRs and, once the last deployment is
gone, the date shard itself. Date shards are found by their
`matching.io/options-chain`/`matching.io/options-chain-date` labels, so a shard is still cleaned up
when an earlier reconcile already pruned its deployments and `SymbolDeployment` CRs. The date's PVCs
then follow the operator's `--retention-seconds` window (the quickstart uses seven days) before the
operator deletes them.

Size a per-date shard for:

```text
children = strikes * 2 + headroom
```

A 21-strike ladder is 42 children **per pod** on each of the three pods (126 processes per date).
The quickstart template uses `packing.maxProcessesPerPod: 64`, so 42 fits with headroom. The
single-shard policy still works for small/curated chains; size it by
`strikes * 2 * liveExpiries + headroom`. Do not exceed the shard cap; split by date
(`shardPerExpiry`) or by strike bucket when the chain outgrows one supervisor.

### 11.2 Remove the one-expiry-per-shard guard

`render_option_ledger_service` currently rejects a supervisor shard that serves two
`OptionExpiry` objects ("use one OptionExpiry per supervisor packing"). That guard was a
first-slice simplification, not an engine constraint. Every contract already has its own child
process, symbol, target, port, data dir and Raft group. Relax it to per-contract validation:

- unique `series`/`contract`/`target`/`symbol_id`;
- unique slot and HTTP port within the shard;
- `shard_processes <= maxProcessesPerPod`;
- no two active deployments on the same slot;
- the same release/wire/snapshot across the shard;
- a contract's `OptionExpiry` may be any date in the same underlying/cell.

This is what makes a single shard host today's and tomorrow's chains without new pods.

### 11.3 Slots and data directories

- Allocate the lowest free slot in the referenced shard.
- Set `raftIdOffset: 0` for a fresh contract group. Raft node IDs are scoped to the contract's
  member set; different contracts may use the same node IDs on different ports.
- Use the series name as the child `--instance-prefix`, so the data directory is unique
  (`.../<series>-<pod>`).
- Reuse a slot only after the previous child has been removed and the supervisor has stopped it.
  The supervisor stops removed children before starting new ones, so the port is free.
- Do not reuse a series name for different terms. A new date/strike/terms = new series name/ID.
- The data directory is retained for `keepDataDays`; add a supervisor retention prune (or a
  documented manual archive) so a daily chain cannot fill the shard PVC. The prune must be
  opt-in, run only after the ledger settlement is final, and never delete an active child's dir.

---

## 12. Failure, recovery and edge cases

| Case | Behavior |
|---|---|
| Operator dies mid-listing | Lease moves; new operator re-derives the same deterministic objects and continues. Partial dates stay non-trading. |
| Operator dies after binding, before ledger reload | Chain waits on the ledger contract status; the ledger file reconciler applies on the next poll. |
| Ledger leader change during contract batch | `ConfigureContract` batch is retried on the new leader; each contract is idempotent. |
| Engine child crash | Supervisor restarts only that child with backoff; the date stays pending until ready. |
| One strike fails to start | Whole date stays `Listed`; `ListingPartial` alert. Operator can inspect/remove the failed series; no partial chain trades silently. |
| Market data not ready | Date stays pending; the target is not enabled; no orders. `DiscoveryNotReady` condition. |
| Anchor stale/missing | No new date; `AnchorStale`; retry every 30 s. If the session opens without a chain, `ListingLate` alert and a manual `fixedAnchor` override. |
| Settlement source outage | Worker stays `Settling`; no invented price; `SettlementOverdue` after the window. |
| Expiry worker down | Contract stays `Expired`/`Settling`; worker supervisor restarts it; operator alert. |
| Ledger down | Contract adds/settlement stop; cancel/reduce may fail; existing HA takes over. |
| Pod loss | Every contract on the pod loses one voter; quorum 2/3 remains; groups catch up. |
| Old date still has positions at delist | Do not remove the binding/engine; keep close-only/halt and alert. The ledger refuses settlement with open orders. |
| Slot reuse race | Supervisor stops the old child before starting the new one; new slug/data dir prevents WAL adoption. |
| Contract ID collision | Planner fails closed with `ChainConflict`; no overwrite. |
| Holiday/weekend | Calendar skips; `holidayPolicy` can choose previous trading day for the last expiry of the week. |
| Early close | `earlyCloses` overrides the close/expiry/last-trade and listing-delay times. |
| DST transition | Local session times resolve to the correct UTC epoch per date; tests pin both spring-forward and fall-back. |
| Corporate action / split | New contract terms require a new template/generation and new IDs; never mutate a live series. |
| Cell deletion | Disable listing first; keep the ledger/retention until settlement; then remove generated objects. No cascade owner reference that could delete a live contract unexpectedly. |

---

## 13. Retention, cleanup and ledger compaction

The control-plane cleanup in the previous sections is not sufficient on its own. The replicated
options ledger is long-lived and currently retains several per-contract structures forever. A
daily chain would grow memory, apply cost, snapshot size and replica-install time even after every
pod, CR and market-data registration is gone.

This section is the **ledger resource contract** for daily expiry. The rule is:

> Execution state is removed when a position closes or a contract retires. Settlement/audit
> state is retained only for a bounded terminal window; the ledger is not an indefinite per-user
> archive.

### 13.1 Current growth audit

The following table is the current `OptionState` audit (`options_ledger/src/state.rs`). “Bounded”
means an existing explicit cap; “leak” means it grows with every contract, user-contract or day.

| State | Scope | Current behavior | Status | Required cleanup |
|---|---|---|---|---|
| `positions` | `(user, contract)` | Removed on every full close, liquidation and settlement (R0); load trim converges older snapshots | Bounded — open positions only | Done (R0); keep the load trim |
| `settlements` | contract | One `ExpirySettlement` per contract, never removed | **Leak** — one per daily expiry | Terminal-contract ring; remove with the contract |
| `settlement_records` | `(contract, user)` | One `OptionSettlement` per settled position; intentionally kept for history | **Leak** — the largest vector: users × contracts/day | Global cap + oldest-by-`seq`; remove with the contract; archive older |
| `contracts` | contract | `OptionContractSpec` never removed | **Leak** — one per daily strike/right | Terminal-contract ring; remove when no orders reference it |
| `settlement_cursor` | contract | Last settled user; removed when settlement completes (R0) | Bounded | Done (R0) |
| `target_status` | target | Close-only gate; removed at delist (R0); a write for a pruned target is a no-op | Bounded | Done (R0) |
| `engine_cursors` | `(target, engine)` | Ingest cursor; kept at delist so the ingestor can drain | Small but unbounded | Remove with the terminal contract (R1) |
| `margin_decisions` | decision | Idempotent margin decisions; never removed | **Leak** — daily risk adjustments | Cap terminal decisions; keep active ones |
| `liquidation_decisions` | decision | Frozen forced-close decisions; never removed | **Leak** — daily liquidations | Cap terminal decisions; archive |
| `transfers` | transfer id | Idempotency for credit/debit/insurance; never removed | **Leak** — bridge/funding activity | Cap; prune with the bridge terminal ring where possible |
| `insurance` | pool | One fund/account per pool; a unique pool per contract would grow | Config-dependent | One pool per underlying; cap pools |
| `risk_checkpoints` | underlying | One checkpoint per underlying; the `marks` vector covers every contract in the pricer file | `marks` can grow | Filter to retained, active contracts on write |
| `orders` | order | Terminal ring `TERMINAL_ORDER_LIMIT = 100_000` | Bounded | Existing |
| `outbox` / leases | order | Removed when the order is pruned | Bounded | Existing |
| `holds` | order/position | Released when the order terminates | Bounded | Existing |
| `client_keys` / `user_orders` / `sequence_orders` | order | Removed with the order | Bounded | Existing |
| `seen_fills` | fill | Ring `SEEN_FILL_LIMIT = 1_000_000` | Bounded | Existing |
| `bridge_transfers` | transfer | Ring `TERMINAL_BRIDGE_LIMIT = 10_000` | Bounded | Existing |
| `accounts` | user/asset | One row per user/asset plus clearing/fee/insurance | Bounded by users | No |
| `risk_policies` / `bridge_backing` | underlying/asset | One row per underlying/asset | Bounded | No |

**R0–R4 status (2026-12-11):** §13.2 items 1–8 are implemented in `options_ledger` (no wire
command or snapshot shape change). R1 adds `TERMINAL_CONTRACT_LIMIT = 10_000`,
`SETTLEMENT_RECORD_LIMIT = 500_000`, `MARGIN_DECISION_LIMIT`/`LIQUIDATION_DECISION_LIMIT` = 100_000,
`TRANSFER_RECORD_LIMIT = 100_000` and `INSURANCE_POOL_LIMIT = 1_024`, with `BTreeMap` pruning by
sorted key (deterministic, not wall-clock) and per-contract decision indexes rebuilt on load.
Contract pruning removes its settlements, records, decisions, cursors, target gate, checkpoint
marks and empty insurance pool. R2 filters checkpoint marks for unknown/terminal contracts into
`options_ignored_marks`; R3 appends pruned rows to `<archive-dir>/terminal.jsonl` before removal;
R4 applies the fill-side reduce-only clamp. The optional replicated time-based retention (wire/
snapshot v3) remains deferred. A zero-size position with residual margin still fails `validate`.

Concrete scale example: 18 contracts/day and 1,000 active users.

- closed positions: 18,000/day → ~6.6M/year, all dead entries today;
- settlement records: 18,000/day → ~6.6M/year;
- contracts + settlements: 18/day → ~6,570/year;
- decisions/transfers: volume-dependent, unbounded;
- snapshot cloning/encoding touches all of it on every snapshot.

The first fix is therefore **not** a retention command; it is to stop retaining dead execution
state. Two bounded structures are still hot at daily scale: `record_terminal_order` does an O(n)
`terminal_orders.contains` at the 100k cap (add a derived `FxHashSet<OrderId>` membership index),
and `settlements_for_user` scans all retained records (add a derived per-user index if reads
become hot). Neither changes the state shape.

### 13.2 Cleanup on close, liquidation and settlement

These are deterministic changes inside existing commands. They add no command and no wire/snapshot
shape change.

1. **Normal full close** — `apply_position_side` currently inserts a zero/`Closed` position after a
   fill. Change it to remove `(user, contract)` from `positions` and `user_positions` when the
   resulting size is zero. A partial close keeps the entry; a flip keeps the entry with the new
   side. The realized PnL is already reflected in the account cash; `positions_view` only exposes
   open positions today, so no public read regresses.
2. **Liquidation** — `liquidate_position` currently zeroes the position and keeps it. Remove the
   entry after writing the frozen `OptionLiquidation`; the decision record remains the audit.
3. **Settlement** — `settle_position` currently zeroes the position and keeps it. Write the
   `OptionSettlement` record, then remove the position. This also makes `settle_expiry`’s
   “remaining positions” scan proportional to open positions, not all historical users.
4. **Settlement cursor** — when `settle_expiry` sees no remaining open positions and marks the
   contract `Settled`, remove `settlement_cursor[contract]`.
5. **Delist** — when `SetContractStatus` moves a contract to `Delisted`, remove `target_status`,
   `settlement_cursor`, and any `reduce_reserved` keys. `SettleExpiryBatch` refuses to start or
   continue while any non-terminal order remains, and `Settling` refuses new orders so no order
   can appear between settlement pages. Keep `settlements`, `settlement_records`
   and the contract spec for the terminal window. Tighten the terminal transition: `Settled` is
   legal only with a settlement record, no open positions and no live orders; `Delisted` is legal
   only from `Settled` with the same conditions; a duplicate `SettleExpiryBatch` on a `Delisted`
   contract is an idempotent `done` that never regresses the status to `Settled`.
   Without that guard, a late worker/CLI call could put a delisted contract back into the terminal
   ring, reopen a position, or confuse the prune predicate.
6. **Do not remove `engine_cursors` at delist.** The ingestor may still be draining the last page.
   Remove the cursor with the terminal contract, after the operator has removed the target from
   the ingestor and the no-order/retention gate below has passed. Ignore a target-status write
   when every contract for the target is delisted or gone, so a stale worker cannot recreate the
   entry after delist/pruning.
7. **Load-time trim** — extend `trim_terminal_on_load` to remove zero-size closed positions,
   remove `settlement_cursor` for contracts with no open positions, apply the caps in §13.3, and
   only then `rebuild_derived`. Apply it on both the local reopen path and the learner
   `InstallSnapshot` path. A zero-size row with residual margin is retained so `validate`
   refuses the snapshot (a full close must release the entire margin claim). Do **not** remove
   `engine_cursors` here; they are removed with the terminal contract. This makes an old snapshot
   converge without a migration.
8. **Terminal fill guard** — once a contract is `Settled`/`Delisted`, ignore a fill event for it
   (count it as skipped) instead of applying it. A late event must not reopen a position after
   settlement; otherwise the terminal contract can never satisfy the no-open-position prune
   predicate. `Settling` accepts no new orders (not even reduce-only): the ledger owns every
   position from the first settlement page, so a late reduce-only fill cannot race the pages.
   In-flight events for terminal orders are clamped to zero open volume. Fills for
   `ExpiryHalt` remain order-sequenced until the contract reaches `Settling`.

`positions` is the only structure that grows per user-contract even for contracts that never reach
expiry; fixing it is the highest-value change.

### 13.3 Bounded terminal history

After execution state is removed, the remaining history is bounded by deterministic caps. The caps
are **compiled constants**, not per-voter flags, so every replica applies the same prune.

| Constant | Starting value | Prunes |
|---|---:|---|
| `TERMINAL_CONTRACT_LIMIT` | 10,000 | Settled/delisted contract specs + their settlement records and per-user records |
| `SETTLEMENT_RECORD_LIMIT` | 500,000 | Oldest per-user `OptionSettlement` rows across terminal contracts |
| `MARGIN_DECISION_LIMIT` | 100,000 | Oldest margin decisions for terminal contracts |
| `LIQUIDATION_DECISION_LIMIT` | 100,000 | Oldest liquidation decisions for terminal contracts |
| `TRANSFER_RECORD_LIMIT` | 100,000 | Oldest transfer idempotency records |
| `INSURANCE_POOL_LIMIT` | 1,024 | Reject a new pool beyond the cap; one pool per underlying is the reference |
| `TERMINAL_ORDER_LIMIT` | 100,000 | Existing terminal order ring |
| `SEEN_FILL_LIMIT` | 1,000,000 | Existing fill dedupe ring |
| `TERMINAL_BRIDGE_LIMIT` | 10,000 | Existing bridge terminal ring |

The values are starting points, not promises. Size `SETTLEMENT_RECORD_LIMIT` from the snapshot
budget: an `OptionSettlement` is roughly 100 B on the wire, and the snapshot also clones/encodes
the terminal order and bridge rings. Measure with the 30-day rotation test and target a snapshot
well below `--max-snapshot-bytes` (for example 50%). If the cap is exceeded by **active**
contracts, do not prune active data; alert and archive/capacity-plan instead.

Algorithms:

- **Terminal contract ring.** Maintain a derived `BTreeSet<(created_seq, ContractId)>` from
  `settlements` (not serialized; rebuilt on load). When the count of `Settled`/`Delisted` specs
  exceeds `TERMINAL_CONTRACT_LIMIT`, take the oldest settlement whose contract:
  - has no entry in `orders` (any state, including retained terminal orders),
  - has no open positions,
  - is not referenced by an outbox lease.

  Remove, as one unit: `contracts`, `settlements`, all `settlement_records` for the contract,
  `settlement_cursor`, `target_status`, `engine_cursors`, and margin/liquidation decisions for the
  contract. If orders still reference the contract, skip it and try the next-oldest; the global
  terminal-order cap guarantees the order eventually ages out. This keeps `validate` consistent:
  no `Settled` spec without a settlement, no order/position without a contract. The ring accepts
  `Settled` as well as `Delisted`; the cap is large enough (months) that the 24h delist worker has
  long finished. A stale worker that sees `UnknownContract` treats it as already terminal and
  stops, rather than recreating state or retrying forever.
- **Bootstrap tombstones.** The ledger has no retired-contract tombstone today. Remove a retired
  contract from the mounted `contracts.json` **before** the terminal ring drops the spec; a stale
  bootstrap file could otherwise re-add it with `ConfigureContract` and recreate the state. V1
  relies on the operator ordering in §13.6. A compact retired-contract watermark (per underlying,
  using the deterministic id ranges) or a `ContractRetired` rejection is a later v3 follow-up if
  the bootstrap can lag arbitrarily.
- **Settlement record cap.** Maintain a derived `BTreeSet<(seq, ContractId, UserId)>` from
  `settlement_records`. While over `SETTLEMENT_RECORD_LIMIT`, remove the oldest record **whose
  contract is `Settled`/`Delisted`**. Never prune a record for `Settling`; it is part of the
  paging/dedupe path (`settle_expiry` checks `settlement_records` before settling a user) and may
  be needed to avoid a double settlement. If the cap is exceeded by settling/active records, leave
  them and alert. The contract-level `ExpirySettlement` and spec may remain; only the per-user
  history is dropped. A single very large contract may retain only its newest per-user pages while
  the contract-level settlement remains. This bounds a single very large contract; archive before
  this point if complete per-user audit is required.
- **Decision caps.** Maintain derived `(seq, decision_id)` indexes. Prune decisions only for
  `Settled`/`Delisted` contracts while over the cap. Do not prune a decision for an active
  contract: the decision id is the idempotency key for a possible retry. If active decisions alone
  exceed the cap, alert; active contracts are bounded by the chain capacity.
- **Transfer cap.** `TransferRecord` has no sequence/timestamp today. V1 uses a derived sorted
  `TransferId` set and removes the smallest ids while over `TRANSFER_RECORD_LIMIT`, but never a
  record whose id is still pending in `bridge_pending`/`bridge_transfers`. Bridge transfers also
  have the existing 10k terminal ring; when a bridge transfer is pruned, remove its idempotency
  record if it has no other use. If strict FIFO is required, add `created_seq` to
  `TransferRecord` in a later snapshot v3 rather than a local clock.
- **Insurance pools.** The listing template must use one pool per underlying (the default `1`).
  Do not derive the pool from the contract id. `configure_contract` rejects a new pool beyond
  `INSURANCE_POOL_LIMIT`; when the last contract for a zero-balance pool is pruned, remove the
  fund/account.
- **Risk checkpoint marks.** `SetRiskCheckpoint` currently rejects a mark for an unknown contract.
  Change it to validate marks against the retained contracts, **ignore** marks for unknown or
  terminal contracts, and store only the known active marks. This prevents the `marks` vector from
  growing with the pricer file and avoids a hard failure when the pricer projection lags the
  ledger prune. Count ignored marks in a metric. When a contract is pruned, also remove its mark
  from the current checkpoint(s); the next checkpoint write filters anyway.

### 13.4 Determinism, snapshot and release

- Pruning happens only inside `apply`, driven by replicated fields (`seq`, `created_seq`,
  `OptionSettlement.seq`) and compiled caps. No wall clock, no local config.
- `trim_terminal_on_load` applies exactly the same rules to a loaded snapshot; it runs before
  `rebuild_derived`. Apply it in both the local `read_snapshot` path and the received
  `install_snapshot`/`decode_snapshot` path, **before** `validate`, so an older snapshot with
  closed positions is normalized rather than rejected by the new invariant.
- The state **shape** does not change for §13.2/§13.3 (no new serialized fields), but the replay
  semantics do: an old binary keeps closed positions/old history, the new binary removes them.
  All options voters must run the same release, or the group must be stopped for the upgrade. Do
  not roll voters one at a time across this change.
- A replicated time-based retention policy, or a `PruneRetention` command, is a later options
  wire/snapshot **v3** change. It is not required to prevent unbounded growth; the caps above are
  deterministic and sufficient. It is the right follow-up when the product wants “keep N days”
  instead of “keep the terminal ring.”
- Snapshot size is a first-class budget. Add `options_snapshot_bytes` and a warning at 70% of
  `--max-snapshot-bytes`; a replica install must not fail because the chain retained a year of
  per-user settlement rows.

### 13.5 Read/API behavior after prune

- `position:<user>:<contract>` returns `None` after a full close/liquidation/settlement (it
  already returns `None` for a closed position, so the public behavior is unchanged).
- `settlements:<user>` and `settlement:<contract>` return only the retained terminal window. Older
  history is archived or gone; the BFF/terminal must render an empty/archived state rather than
  an error.
- `contract:<id>` returns `None` after the terminal contract ring drops the spec. The BFF must not
  fabricate a contract; the chain drops it and history reads are best-effort.
- `liquidations:<user>` returns only retained decisions.
- `order:<id>`/order history is already bounded by the terminal order ring; do not tie contract
  pruning to order history reads.
- The operator must prune its own projections on the same schedule: `OptionLedgerService
  .spec.contracts`, `OptionExpiry`/`OptionSeries`, `TradingSymbol`/`SymbolDeployment`/`SymbolRoute`,
  `MarketDataRegistration`, `processes.json`, `workers.json`, the pricer projection, BFF dynamic
  targets and dispatcher/ingestor targets. A ledger record without a CR is safer than a CR without
  a ledger record; keep the CR for the ledger retention window, then remove both.

### 13.6 Control-plane order of operations

```text
close-only -> halt/cancel -> settle -> settled/delisted
  -> retention elapsed, Ledger reports every contract Delisted, terminally Settled, or archived
  -> label/catalog-discovered date: remove bindings, disable routes/deployments
  -> wait for ingestor/dispatcher/worker/feed drain and engine child stop
  -> delete generated CRs and per-date shard; delete empty template shard once snapshot is in status
  -> ledger terminal prune may run independently (cap/ring)
  -> PVC retention window, then prune shard data directory
```

The ledger prune is deterministic but not operator-confirmed; it can happen before or after the CR
removal. Therefore the operator’s phase projection must treat a missing ledger settlement/spec
for an already-`Delisted`, retention-elapsed CR as **archived**, not as `Settling` (see §10.4).
The pricer projection must drop a retired contract **before** the ledger drops its spec; otherwise
`SetRiskCheckpoint` would receive a mark for a missing contract. The filtering in §13.3 makes the
ledger tolerant of the lag, but the projections should still move first.

### 13.7 Metrics, invariants and acceptance tests

Add to the existing options status `/metrics`:

```text
options_contracts
options_contracts_trading
options_contracts_settled
options_positions
options_settlements
options_settlement_records
options_terminal_contracts
options_margin_decisions
options_liquidations
options_transfers
options_engine_cursors
options_target_status
options_snapshot_bytes
options_trimmed_contracts_total
options_trimmed_settlement_records_total
options_trimmed_decisions_total
options_trimmed_transfers_total
options_risk_marks_ignored_total
```

Invariants (assert in `validate`/tests):

- no position has `size == 0` or `state == Closed`;
- every position/order references a retained contract;
- every `Settled`/`Delisted` spec has an `ExpirySettlement`;
- no target status or engine cursor remains for a pruned contract;
- terminal contract count is at or below the cap plus the bounded set of contracts still
  referenced by the terminal-order ring; settlement-record/decision/transfer counts are at or
  below their caps (active/settling records may exceed the record cap only until they become
  terminal, and are alerted);
- `state_hash` is identical across replicas replaying the same sequence;
- a snapshot round-trip and an old-snapshot load trim to the same bounded state.

Acceptance tests:

- normal full close removes the position (long, short, partial-then-full, flip);
- liquidation removes the position; settlement removes the position and cursor;
- `Delisted` requires `Settled` + a settlement record; a later `SettleExpiryBatch` is idempotent
  and does not regress the status;
- a fill event for a `Settled`/`Delisted` contract is ignored and cannot open a position;
- a terminal contract with retained orders is not pruned until the orders age out;
- terminal ring/caps prune the oldest settled contract and keep active contracts;
- a 30-day simulated rotation with 100–1,000 users keeps positions/records/contracts within the
  caps, snapshot size stable, and apply/snapshot latency flat;
- restart/replay from a pre-prune snapshot converges to the same bounded state;
- read-after-prune returns `None`/empty without panic; metrics show the trim counters;
- checkpoint marks for a pruned contract are ignored, not fatal.

### 13.8 Implementation slices

| Slice | Scope | Gate |
|---|---|---|
| **R0** | Remove positions on full close/liquidation/settlement; remove settlement cursor on done; delist target/cursor cleanup; load-time closed-position trim; `Delisted` transition + terminal fill guard; no orders/liquidation during `Settling`; residual-margin validation | position count = open positions; late fill/status cannot reopen a position; settlement cannot race an order; existing e2e/snapshot tests pass |
| **R1** | Terminal contract ring + settlement-record/decision/transfer caps + derived indexes (**done**) | 30-day rotation bounded; `validate` and state-hash replay pass |
| **R2** | Risk-checkpoint mark filtering; insurance pool cap; metrics/alerts (**done**) | old pricer file cannot grow checkpoint marks; `/metrics` bounded |
| **R3** | Archive/export before prune and optional replicated time-based retention (wire/snapshot v3) (**done for the archive; v3 deferred**) | audit history preserved; voters upgrade together |

R0 is behavior-only and can land before the wire/snapshot work; it removes the largest dead-state
leak. R1 needs no new wire command if the caps use existing `seq`/`created_seq` fields and derived
indexes, but it changes replay semantics, so all options voters must run the same release.

---

## 14. Observability

Add these to the existing operator metrics (no new pod):

```text
options_chain_reconcile_total{result="ok|error"}
options_chain_expiries
options_chain_contracts{state="ready|pending|failed"}
options_chain_listing_lag_seconds
options_chain_next_listing_timestamp_seconds
options_chain_settlement_age_seconds
options_chain_slot_usage{shard="qqq-options"}
options_chain_retained_contracts
options_chain_conflicts_total
```

Conditions on `OptionLedgerService.status`:

- `ListingReady` — the next date is fully materialized and ready.
- `ListingPartial` — some contracts are not ready.
- `ListingLate` — the session opened without a complete date.
- `AnchorStale` — no fresh underlying price.
- `CapacityExceeded` — the referenced shard has no free slots.
- `SettlementPending` / `SettlementOverdue`.
- `RetentionPending`.

Alerts:

- `OptionsChainListingLate` (warning/critical near the open),
- `OptionsChainPartialReady`,
- `OptionsChainAnchorStale`,
- `OptionsChainCapacityExceeded`,
- `OptionsSettlementOverdue`,
- `OptionsChainConflict`,
- `OptionsChainRetentionStuck`,
- `OptionsLedgerRetentionHigh` (terminal contracts/records above 80% of a cap),
- `OptionsLedgerSnapshotLarge` (`options_snapshot_bytes` above 70% of `--max-snapshot-bytes`).

The manager GUI's existing options view can show the chain block, the next listing time, the
anchor/strikes and a read-only plan preview. No new service.

---

## 15. Rollout plan

### D0 — Schema and read-only plan (done — 2026-12-11)

- Added `OptionLedgerService.spec.listing`/`status.chain` and `OrderSystem.spec.optionsDiscovery`
  as additive fields; a cell without `listing` serializes and renders exactly as before.
- Added the pure calendar/ID/strike planner in `k8s_control_plane/src/options_plan.rs` and the
  read-only manager endpoint
  `GET /api/v1/option-ledger-services/{name}/plan` (optional `?nowMs=`, `?anchor=`,
  `?underlying=`). It prints the next dates, strikes, contract/series/target IDs, capacity and
  conflicts without writing.
- The planner supports `UTC` and `America/New_York`, US DST, holidays, early closes and the
  `listingLeadTradingDays` rule; a due date is reported with `due: true`.
- Tests: exact DST spring/fall instants, UTC sessions, holiday/weekend skip, early-close and
  holiday-shifted listing times, zero lead, the worked 650-call ID, ladder rounding/limits, anchor
  override and missing anchor, an invalid-schedule matrix, capacity boundaries, existing-series
  and idempotent binding behavior, exact next-listing/due times, and the API preview's
  determinism, override, 404 and "writes nothing" paths. The operator RBAC now grants
  `create/delete` on the five generated catalog kinds; materialization is D1.
- **Lab deployment (2026-12-11).** The `match-quickstart` OrbStack cell runs options/control-plane
  images `0.0.34` with a `listing` preview block (fixed anchor 650, dry-run) on the live
  `quick-options-ledger` CR. The R0 restart trimmed the closed position count from 2 to 1 while the
  20-contract static chain stayed Ready, and
  `GET /api/v1/option-ledger-services/quick-options-ledger/plan?anchor=630.35` returns the next
  dates/strikes/ids with the expected `capacity_exceeded`/`slot_conflict` conflicts: the lab shard is full at 20
  children, so D1/D4 need a larger shard or a smaller plan. No generated object was written.

### D1 — Materialize a date (D1a/D1b done — 2026-12-11)

D1a (landed 2026-12-11):

- A pure planner/materializer (`k8s_control_plane/src/options_chain.rs`) allocates a deterministic
  supervisor slot and HTTP port (date ring × ladder), builds
  `OptionExpiry`/`OptionSeries`/`TradingSymbol`/`SymbolDeployment`/`SymbolRoute`, verifies immutable
  terms and appends the sorted binding union. Slot/capacity/ID/underlying/duplicate conflicts are
  hard errors; nothing is partially materialized.
- The operator applies the generated CRs with `matching.io/options-chain[-date]` labels, patches
  `OptionLedgerService.spec.contracts`, reloads the catalog in the same reconcile and skips a
  failed service instead of pruning it.
- The one-expiry-per-supervisor-shard guard is removed; two live dates render in one shard.
- `openTs` flows through `OptionExpiry`/`BootstrapContract`; a future date bootstraps `Listed`, the
  expiry worker accepts `--open-ts` and promotes at the open, and the operator phase reports
  `Listed` before the open. Tests cover idempotent re-run, two dates, conflicts, bootstrap and
  worker promotion. Materialization is gated by `listing.dryRun: false`; the quickstart keeps
  `dryRun: true` because its 20-child shard is full.

D1b (landed 2026-12-11):

- `OptionLedgerService.status.chain` is populated with a revision, `nextListingAtMs`, the sorted
  expiry rows (contracts/ready/phase) and `readyContracts`/`totalContracts`.
  `ListingPartial`/`ChainReady`/`SettlementPending` conditions report the gate. Revision increments
  only when the generated set or the ready/phase projection changes. The status deliberately
  carries no per-reconcile timestamp: a field that changes on every pass would make the operator's
  own status write wake its CRD watch and busy-loop reconciliation.
- Per-contract readiness checks the engine deployment (`ready` + `configured`), the market-data
  `/ready` symbol (or the registration fallback), the replicated ledger status (`Listed`/`Trading`)
  and, in supervisor mode, the `expiry-<id>`/`risk-<id>` worker processes from `/processes`.
- The operator renders the pricer projection (`<cell>-pricer`: pricer-shaped `contracts.json` and
  the snake_case risk policy) from the same resolved contract set as the ledger bootstrap.
- `strike.anchor: previous_close` accepts `strike.previousCloseUrl` with a `{close|price}` object,
  a Binance kline array or an array of objects; the last row wins and `maxAnchorAgeMs` still
  applies. The quickstart uses `fixed`; `live_index` remains supported.
- Tests: readiness/revision projection, dynamic target file, operator-idempotent materialization
  and the existing planner/materializer cases.

### D2 — Zero-restart pickup (done — 2026-12-11)

- The options ledger watches `--bootstrap-contracts` (5 s content hash) and submits missing
  `ConfigureContract` commands in `Batch` groups of 128; a changed risk policy is re-applied. It
  never deletes a contract that disappears from the file.
- `options-dispatcher` and `options-ingestor` accept `--targets /etc/options/targets.json` and
  reconcile on a content hash; a changed engine address restarts only that target lane, and a
  removed target stops it.
- The BFF merges `options-targets.json` with the static `targets.json` atomically, rejects
  duplicate ids, and reloads on a content hash. The static file keeps the pod-template hash; the
  dynamic file does not roll the Deployment.
- The operator renders `<cell>-targets` (dispatcher/ingestor), `<cell>-pricer` (pricer) and
  `<system>-options-targets` (BFF) from the resolved contract set. The quickstart pricer mounts the
  rendered ConfigMap instead of a hand-maintained contract list.
- Acceptance: `kubectl get pods` restart counts unchanged across a listing; the new date appears in
  `/options/v1/chain` and accepts an order without a rollout (lab evidence below).

### D3 — Settlement and retirement (done — 2026-12-11)

- The operator projects `Settling`/`Settled`/`Delisted` from the ledger console summary, never from
  the calendar alone: a calendar `Settled` without a ledger settlement record becomes `Settling`;
  a ledger phase further along is never regressed; a missing ledger contract for a CR already
  `Delisted` stays `Delisted` (terminal ring archived it).
- The expiry worker's settlement adapter accepts the native `{price, tsMs}` quote, `{close,
  closeTime}`, Binance kline arrays and arrays of objects, so the existing market-data service
  (`/klines`) or an external closing endpoint can be a source. A missing/stale quorum still leaves
  the contract `Settling` and never invents a price.
- Retirement: after the ledger reports every contract terminal — `Delisted` or `Settled` after
  `settlementTs + settlementDelayMs + delistAfterMs` — and
  `settlementTs + settlementDelayMs + keepExpiredDays` has elapsed, the operator discovers the
  date from labels or catalog references (including unlabeled manifest-owned chains) even if its
  service bindings were already dropped, removes the bindings, pauses routes/deployments, confirms
  targets/feeds/workers/engine children drained, then deletes the generated
  deployment/route/series/symbol/expiry CRs and per-date shard. The ledger settlement history
  remains. The ingestor drains bounded pending pages on target removal,
  the worker supervisor gives removed/changed children a 30 s SIGTERM drain, the engine
  supervisor accepts `--data-retention-days` and prunes retired `<prefix>-<raft-id>` data
  directories that have been idle for the window; active prefixes and fresh orphans are never
  touched.
- Tests: fail-closed phase projection, settlement adapter shapes, source-outage/restart paths
  (`options-expiry`/`options-risk` worker tests), exact waterfall (`options_e2e`), the label and
  catalog orphan discovery/retirement predicates, drain gate checks and the supervisor data-retention test.

### D4 — Live daily rotation (done — 2026-12-11)

- Run the QQQ lab cell with `listing.enabled` for daily expiries.
- Rotate at least three dates: list T+1 while T trades; settle T; remove T; list T+2.
- Failure drills: operator kill, ledger leader kill, market-data not ready, settlement source
  outage, shard pod loss.
- Measure: 36-child shard, child start time, listing lead time, settlement completion time,
  pod/restart counts, PVC growth.

The lab drill is `scripts/options-daily-rotation.sh`:

```sh
./scripts/options-daily-rotation.sh plan   # read-only T/T+1/T+2 planner preview
./scripts/options-daily-rotation.sh live   # raise liveExpiries and prove zero restarts
./scripts/options-daily-rotation.sh pods   # restart counts for the chain, BFF and control plane
```

### D5 — Weekly chain rotation and administrative cleanup (done — 2026-12-23)

- Planner `cadence: weekly` with `expiryWeekday` (default Friday), holiday rollback inside the
  week, and retired-date slot refill; `GET .../plan` previews weekly dates with the same
  conflict/capacity checks.
- Automatic successor rotation and Trading gate: `session.openTime: ""` omits the pre-open gate
  (`open_ts: 0`) so a listed chain is `Trading` immediately, `listingLeadTradingDays` accepts up to
  60 so a gap of retired historical dates can still schedule the next valid weekly date, and the
  per-date shard planner waits for the expired generated date to retire before materializing the
  next date. `ChainReady`/`ListingPartial` ignore terminal `Settled`/`Delisted` expiries so the
  historical chain does not keep the active chain unready.
- Manager close endpoint + operator admin-closed sweep: records the date in `retiredDates`, marks
  the date's `OptionExpiry` `adminClose` (optional `settlementPrice`) so the expiry worker runs
  atomic `AdminCloseContract` (expires open orders, releases holds/margin, settles positions,
  delists), disables routes, waits for ledger `Delisted`, then drains/removes bindings, workers,
  engine children, targets, generated CRs and the per-date shard while retaining ledger history.
- Market-data retirement cleanup (2026-12-23): closing a date removes its feed runtimes/tasks
  (`/ready.tasks` drops back to the live feed count), closes spool writers, clears history
  writer/merge-lock/retry state, and keeps only 10-minute/1,024-entry identity tombstones plus the
  lightweight history query catalogue. Before the fix the old live process showed 120 feed tasks
  for 28 live symbols; after the `matchengine-marketdata:0.0.41-mdmem1` rollout and closing staged
  `270129`/`270205`, it held 28 feed tasks with 4 temporary tombstones and zero pending
  rows/dropped events.
- **Ledger rotation contract:** administrative close now drives the replicated
  `AdminCloseContract` path: working orders are expired and their holds released, open positions
  settle against the explicit price/fallback or fresh risk checkpoint (releasing short margin and
  using the insurance/shortfall waterfall), settlement records are written, and contracts become
  `Delisted`. Historical execution state (orders/holds/positions) is therefore cleared before the
  operator removes bindings/workers/engines. Contract specs and settlement history remain bounded
  by the terminal caps above (live audit before this change: 368 contracts: 20 trading, 84 settled,
  126 delisted, 138 listed from retired dates); a separate replicated archive/prune command for
  terminal history remains a future ledger release. Live acceptance after rollout closed all 138
  retired-date `Listed` contracts with `AdminCloseContract` at the fresh checkpoint price, leaving
  20 `Trading`, 84 `Settled`, 264 `Delisted`, 0 `Listed`, and active-chain positions/holds intact.
- Lab drill: `scripts/options-weekly-rotation-drill.sh` stages a temporary small weekly chain
  through the manager API, proves zero restarts of pre-existing pods, disables the planner for the
  cleanup check, closes the date through the manager endpoint, verifies
  worker/target/engine/shard cleanup, and restores the baseline single-chain policy. Run `status`
  first; `rotate` leaves `quick-options-261225` untouched.
- **Lab evidence (2026-12-23, OrbStack `match-quickstart`, images `0.0.41-rotate3`,
  `matchengine-marketdata:0.0.41-mdmem1`).** The drill
  staged `qqq-270122` (650 call/put, contracts `685360640/685360641`, per-date shard
  `quick-options-270122`) with zero UID/restart changes across 54 pre-existing pods, verified the
  worker supervisor ConfigMap picked up the new expiry/risk contracts, then closed the date through
  `POST .../chains/270122/close` (`removedBindings=2`, `disabledDeployments=2`, `disabledRoutes=2`).
  The operator drained and deleted its OptionExpiry/Series/Symbol/Deployment/Route CRs, shard
  StatefulSet/pods, worker config entries, dispatcher/ingestor and BFF targets and MDRs, then the
  baseline `qqq-261225` 20-contract chain was restored with ledger history intact. Earlier drill
  iterations exposed and fixed three real gaps: listing toggle changed `--data-retention-days` and
  rolled the static shard, manager CRD updates stripped metadata labels, and closing a date while
  `liveExpiries` was full immediately materialized the next weekly replacement (now explicitly
  handled by the drill and documented). The 261224/261228 administrative orphans were also removed by
  the new `retiredDates` sweep (the remaining 261224/261228 generated series and expiry records; ledger history retained) leaving
  `quick-options-261225` as the only options expiry. Retired date PVCs follow the existing
  `--retention-seconds` (7-day) retention path.

`plan` calls the manager `/plan` endpoint with `nowMs` offsets and prints the date, contract count
and the first deterministic contract ids for T, T+1 and T+2. `live` snapshots the restart counts,
raises `spec.listing.session.liveExpiries`, waits for the new expiry in the BFF `/options/v1/chain`,
then fails if any restart count changed. The existing static 20-contract chain is untouched; the
quickstart uses one strike per date (`eachSide: 0`) so the live dates fit the 64-child cap.

The failure evidence is split between the deterministic suites and the lab harness: operator
restart idempotence is covered by the materializer tests and the operator acceptance matrix
(`scripts/operator-acceptance.sh`); ledger leader loss by `options_ha.rs`; a market-data symbol that
is not ready by the readiness projection test; a settlement-source outage by the expiry worker
tests (`workers.rs`), which keep the contract `Settling` without inventing a price; and shard pod
loss by the engine's membership/late-join tests. The multi-day real-clock rotation is the same
mechanism exercised by `live` once per day; the script records the measured child-start and
listing-latency numbers on every run.

**Lab evidence (2026-12-11, OrbStack `match-quickstart`, images `0.0.35`).** The cell started with
`liveExpiries: 2` and the operator materialized `qqq-261211` and `qqq-261214` alongside the static
20-contract `qqq-261225` chain; the readiness gate reached `ChainReady=True` at 24/24 contracts.
`./scripts/options-daily-rotation.sh live` was then run repeatedly from 2 to 10 live dates. Each run
added one date (12-15 through 12-24), the BFF `/options/v1/chain` grew to **40 contracts / 11
expiries**, and `status.chain` converged to **40/40 ready, revision 23** with all status conditions
true. The final run's before/after restart snapshot (including pod UIDs, so a recreated StatefulSet
pod is detected) was identical: engine pods 3×0, options ledger 0,
dispatcher/ingestor/expiry/risk supervisors 0, order BFF 0, manager/operator 0 (the bridge and
pricer kept their pre-existing restart counts of 1). A buy order on `qqq-650c` resolved through the
operator-rendered `quick-orders-options-targets` ConfigMap (the static options target list is now
empty), reserved premium and bound to the engine at sequence 2 (`state=open`, `held=100`).

The dates were `Listed` pre-open at the drill time, so no new-risk order could be placed on them;
that is the intended `openTs` gate. Settlement/retirement is exercised by `options_e2e.rs` and
`workers.rs` (source outage, restart at every phase, exact waterfall) rather than by advancing the
lab clock. The pricer projection, dispatcher/ingestor target file and BFF target file all updated
without a pod rollout; the quickstart's demo quote feed was also changed to reload the pricer
projection each loop so its 36-contract snapshot tracks a new date. After the acceptance rotation,
the checked-in quickstart profile was reduced to three daily dates at one 650 strike each (26
contracts/4 expiries: the 20 static contracts plus 12-11, 12-14 and 12-15). The operator reached
26/26 ready with 26 engine children per pod (78 processes total) and zero pod restarts; only 12-11
was `Trading`, while the future dates stayed `Listed` behind their `openTs` gate.

The same lab profile was then expanded to the live-index, 20-plus-strike shape: `strike.anchor:
live_index`, `spacing: "5"`, `eachSide: 10`, `minStrikes: 20` and `placement.shardPerExpiry: true`.
The operator created `quick-options-261211`, `quick-options-261214` and `quick-options-261215`, each
a clone of the supervisor template with 3 pods and 42 children per pod. The live QQQ index was
627.92, so the 21 strikes covered 580–680 with 630 at the center. The lab reached **146
contracts/4 expiries** (126 generated + 20 static), `status.chain` **146/146 ready** and
`ChainReady=True`; the BFF and terminal served 146 rows, and a 12-11 630 call trade filled at engine
sequence 177. The previous 585M contracts remain unbound history after the ladder reset; the
enhanced chains use the 685M block. Generated dates are frozen after their first binding, so a
later index move does not shift contract ids across strikes.

The runtime pieces overlap the existing `#54` S3–S5 slices. This design's D2 provides a narrow
dynamic target file that can land before the full `LiveContract` billboard (#53a/S3): it derives
targets from the existing `OptionLedgerService`/`OptionSeries` catalog and the operator's resolved
contracts, so a new date no longer needs a BFF target-file reconcile or restart. When #53a lands,
the same planner can switch its discovery source to `LiveContract` without changing the lifecycle.
S4 (family-shard readiness/add/remove/upgrade drills) and S5 (live multi-expiry rotation) remain
the acceptance slices, with D1/D2 and D4 providing the daily-chain specific evidence. The listing
planner itself is a new `#54` sub-slice.

---

## 16. Acceptance tests

### Unit / planner

- Calendar produces the next trading date across weekends, holidays and early closes.
- Spring-forward and fall-back produce the correct UTC timestamps for 09:30/16:00 ET.
- Strike ladder: anchor rounding, `eachSide`, min/max, duplicate strikes, sorted indices.
- ID formula: call/put, first/last strike, next date, no collision across dates/underlyings,
  overflow rejection.
- Plan is stable across repeated calls; no object churn when nothing changed.

### Operator / renderer

- A cell with `listing` disabled renders exactly as before.
- A cell with `listing` enabled renders the first date, the binding, the worker entries, the
  registration and the dynamic target file.
- Re-running the reconcile creates no duplicates and does not change `resourceVersion` when the
  plan is unchanged.
- A manually authored conflicting series is rejected, not overwritten; a manual date with the
  same series/binding is skipped rather than recreated (`a_manual_date_is_skipped_instead_of_conflicting`).
- Two expiries in one supervisor shard render successfully; a duplicate slot/port is rejected.
- Capacity exhaustion is a condition, not a partial chain.

### Zero-restart integration

- `scripts/options-daily-rotation.sh live` snapshots restart counts, raises
  `listing.session.liveExpiries`, waits for the new expiry in `/options/v1/chain` and fails if any
  restart count changed. The operator tests also prove the dynamic options target file is not part
  of the BFF pod-template hash and that the supervisor `processes.json` add path leaves the pod
  template unchanged.
- Start a cell with date T. Snapshot `kubectl get pods -o wide` and restart counts.
- List date T+1. Assert:
  - existing engine child PIDs unchanged;
  - no ledger/pricer/BFF/dispatcher/ingestor/worker-supervisor pod restarts;
  - new child on each shard pod; new `workers.json` children; new target in `/options/v1/chain`.
- Place an order on T+1, fill it, and verify the ledger position/account.
- Remove T after settlement; assert its child stops, its target disappears, history reads still
  work, and the PVC data is retained until the retention window.

### Ledger retention

- A 30-day × 18-contract × 100-user rotation stays deterministic: `state_hash` matches across two
  runs, positions are zero, and 540 contracts/54,000 settlement records remain well under the caps
  (`state::tests::a_thirty_day_rotation_stays_bounded_and_deterministic`).
- `terminal_caps_prune_contracts_and_history_deterministically` proves sorted-key pruning,
  per-contract index cleanup and archive records; `risk_checkpoint_ignores_unknown_and_terminal_marks`
  proves stale marks are dropped; `reduce_only_fill_never_opens_the_opposite_side` proves the R4
  clamp.
- A normal full close, liquidation and settlement remove the position entry; partial closes and
  flips keep it.
- `settlement_cursor` is removed when a contract finishes settling; `target_status` is removed at
  delist; `engine_cursors` is removed with the terminal contract.
- The terminal contract ring and settlement-record/decision/transfer caps keep counts bounded over
  a 30-day simulated rotation; an old snapshot trims to the same state on load.
- `validate` passes with no closed positions, every order/position referencing a retained
  contract, and every settled spec carrying its settlement.
- Read-after-prune returns `None`/empty without panic; `options_snapshot_bytes` stays under the
  configured budget.
- Checkpoint marks for a pruned contract are ignored, not fatal.

### Expiry / settlement

- Close-only at cutoff; new risk rejected; reduce-only/cancel allowed.
- Halt cancels working orders; settlement waits for no open orders.
- ITM call/put, OTM, long/short, fee/settlement fee, margin release, insurance draw and shortfall.
- Settlement record immutable; duplicate batches/restarts are idempotent; zero-sum/clearing.
- Source quorum missing → stays `Settling`, no false `Settled`; static lab price path works.
- The settlement adapter accepts `{price, tsMs}`, `{close, closeTime}`, Binance kline arrays and
  arrays of objects (`expiry::tests::settlement_adapter_accepts_close_objects_and_kline_arrays`);
  the operator never projects `Settled` from the calendar alone
  (`retirement_requires_ledger_delist_and_retention`).
- Delist after retention; late positions block removal and alert.

### Failure drills

- Kill the operator after creating half the series; new leader completes the date.
- Kill the ledger leader during a contract batch; retry succeeds without duplicates.
- Stop market data before listing; date stays pending; no target; restart completes.
- Stop the expiry worker; settlement resumes from the replicated cursor.
- Kill a shard pod; all hosted groups retain quorum and catch up.
- Fill the shard slot cap; planner reports `CapacityExceeded` and does not reuse a live slot.

---

## 17. Open decisions

1. **Listing time.** Previous close (1DTE overnight) vs same-day open (pure 0DTE). The design
   supports both; the default is previous close for a full pre-market/session window.
2. **Strike count and spacing.** Nine strikes / 10 points / ±40 is the QQQ reference. A wider
   ladder needs a larger shard or a second long-lived shard. Decide per underlying.
3. **Production process cap.** The conservative 20-child default cannot hold two 18-contract
   dates; the design proposes a measured 64-child options profile. Measure per pod before raising
   it; the lab's 82-contracts-per-pod chain is evidence, not a production guarantee.
4. **Holiday policy.** Skip vs previous-trading-day expiry for the last date of a holiday week.
5. **Partial listing.** V1 is all-or-nothing; a future `allowPartial`/`minReadyRatio` needs a
   product decision.
6. **Intraday strike addition.** The plan intentionally omits it. If needed, add a manual series
   operation; do not silently mutate the listed ladder.
7. **Official close source.** External index URL vs an existing market-data history/settlement
   adapter. Prefer the existing service to avoid a new component; the external URL is the
   zero-code fallback.
8. **Pre-open gate.** Whether the venue wants pre-market trading or a hard 09:30 open. The
   `openTs` gate is small but changes the ledger bootstrap status contract.
9. **Retention.** How long to keep bindings/series/engine data and the ledger’s terminal history.
   The design bounds ledger memory with deterministic caps; an indefinite per-user audit requires
   an archive/projection before the cap. Engine data can be shorter than settlement history.
10. **Corporate actions.** Split/adjustment handling needs a new template/generation and a
    settlement-price adjustment rule; out of V1.
11. **Terminal caps and archive.** §13’s caps are starting values; production needs a measured
    snapshot budget and an archive/projection before older per-user settlement history is dropped.
    A compact retired-contract watermark/tombstone and FIFO transfer ordering are v3 follow-ups.

---

## 18. File and code map

| Area | File(s) |
|---|---|
| Cell/listing schema, status, discovery | `k8s_control_plane/src/model.rs` |
| CRD manifests (additive fields) | `k8s_control_plane/src/crd.rs` |
| Option cell render, bootstrap, workers, registrations, dynamic targets | `k8s_control_plane/src/render.rs` |
| Planner, reconcile, readiness, status, metrics | `k8s_control_plane/src/operator.rs` (new `chain` module) |
| Family-shard validation / per-contract uniqueness | `k8s_control_plane/src/validate.rs`, `render.rs` |
| Operator actuation (`/init`, `ConfigureSymbol`) | `k8s_control_plane/src/operator.rs` (`actuate_catalog`) |
| Supervisor add/remove | `match_engine/src/bin/match_supervisor.rs` |
| Ledger contract bootstrap/hot reload | `options_ledger/src/bootstrap.rs`, `bin/options-ledger.rs` |
| Settlement / phase / waterfall | `options_ledger/src/expiry.rs`, `src/state.rs`, `src/types.rs` |
| Ledger position/history cleanup, caps, trim on load | `options_ledger/src/state.rs` (`apply_position_side`, `liquidate_position`, `settle_position`, `trim_terminal_on_load`) |
| Ledger retention metrics | `options_ledger/src/status.rs`, `src/state.rs` (`OptionStats`) |
| Ledger status reads | `options_ledger/src/status.rs` |
| Pricer contract reload | `options_ledger/src/bin/options-pricer.rs` |
| Worker supervisor reload | `options_ledger/src/bin/options-worker-supervisor.rs` |
| BFF target load/merge | `order_system/src/main.rs`, `src/state.rs`, `src/options_api.rs` |
| Dispatcher/ingestor target reload | `options_ledger/src/bin/options-dispatcher.rs`, `options-ingestor.rs` |
| Reference manifests | `k8s_control_plane/deploy/options-qqq.yaml`, `deploy/quickstart/platform.yaml` |
| Acceptance harness | `scripts/operator-acceptance.sh`, `scripts/quickstart-orbstack.sh` (new daily phase) |
