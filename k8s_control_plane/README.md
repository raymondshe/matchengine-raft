# ☸️ Kubernetes control plane (reference demo)

> **Shared deployment plane:** renders and operates the [Spot](../README.md#spot-service),
> [Perpetual](../README.md#perpetual-service),
> [Delivery futures](../README.md#delivery-futures) and [Options](../docs/options/README.md)
> services — `LedgerService` for spot, `PerpLedgerService` for perpetual,
> `DeliveryLedgerService` for inverse COIN-M delivery futures, `OptionLedgerService` plus
> the option reference-data CRDs for options, plus the shared engine, market-data, order-system and
> terminal CRDs.

Reference implementation of the design in
[`docs/KUBERNETES_CONTROL_PLANE.md`](../docs/KUBERNETES_CONTROL_PLANE.md): the CRD-shaped
catalog, preflight validation, Kubernetes manifest rendering, and the operator's reconcile
decision logic for thousands of single-symbol Raft shards.

This is a **reference manager**, not a production operator. It has either a JSON demo store or a
CRD-backed store that writes through the Kubernetes API server; it has no controller loop, no
admission webhooks and no authentication. It exists to make the design executable and testable:
one command renders the exact manifest set, one command prints what the operator would do next,
and the embedded GUI shows the catalog, validation report, live reconcile plan and a read-only
change dry-run/diff. It never connects to etcd directly.

[![Kubernetes control plane, engine shards, order systems, market data and historical bars](../docs/kubernetes-console-architecture.png)](../docs/kubernetes-console-architecture.html)

[Open the interactive diagram](../docs/kubernetes-console-architecture.html).

![Kubernetes control plane manager GUI](../docs/kubernetes-control-plane.png)

The reference manager GUI has nine top-level views: **matching engine** (shard catalog, packing
mode, validation, preview plan, backup status, image upgrade, manifests, audit and engine-console
links), **market data**, **order systems**, **spots**, **perpetual**, **delivery**, **options**,
**trading terminal**, and **audit** (filtered/paginated operation history with
actor/request/operation/approval IDs, before/after diffs and CSV/JSONL/JSON export). The ledger
views (spots, perpetual, delivery and options) list each cell's voters, workers, contracts or
targets, image and pause/resume actions and a **console** link through the manager proxy; the
read-only consoles themselves are served by each ledger's own status listener (see below). The terminal view lists the nginx-backed WebUI link, pinned md/desk
upstreams, readiness and an image upgrade; it never renders an order ticket or calls engine
`/write` — order entry stays on the order-system BFF. The market-data view has **terminal**
(multi-symbol services with `websocket.fastOnly=false`) and **fast** (single-symbol shard services
with `websocket.fastOnly=true`) second-level tabs. Both market-data tabs are independent of the
selected shard. The order-systems view lists the capacity ranges, engine targets, readiness and the BFF
base URL, plus an **upgrade** action; long target lists show the
first three plus an expandable `+N more of M` scroller. Its image picker lists every
node-cached, running, or catalog-recorded order-system image. The matching-engine shard tabs are
**overview**, **upgrade**, **backup**, **preview plan**, **manifests** and **objects**; the
**backup** tab renders the status published by the scheduled backup Jobs (see below). The
screenshot shows the live `quick-options-261225` shard with 20 option processes Ready,
the generated `quick-options-261214/15/16` date shards, and the packed supervisor spot/perp shards in
the catalog.

The GUI displays one canonical, dash-separated label for every symbol while the underlying
`TradingSymbol`/`SymbolDeployment` names stay lowercase and Kubernetes-safe: spot is `GBP-USD`,
perpetual is `BTC-USDT-PERP`, delivery is `BTC-USD-261225`, and an option is `QQQ-261225-500-C`
(`BASE-YYMMDD-STRIKE-C|P`). The mapping is served as `symbolLabels` on
`GET /api/v1/catalog`; tables keep the internal name in the tooltip. The engine
process/leader, order-system, market-data, perp-market and delivery views all use the same label.

```
k8s_control_plane/
├── src/model.rs       CRD-shaped data model (Cell, SymbolShard, SymbolDeployment, …)
├── src/bundle.rs      ShardBundle + built-in demo catalog
├── src/validate.rs    placement, port, resource, symbol and asset rules
├── src/render.rs      StatefulSet / Services / PDB / NetworkPolicy / ConfigMap
├── src/reconcile.rs   bootstrap, membership, config, routing and upgrade plans
├── src/observe.rs     live observation (pods, engine probes, market-data /ready + /metrics, CR status)
├── src/dryrun.rs      read-only candidate change validation, manifest render and diff
├── src/store.rs       catalog cache, CatalogStore abstraction and JSON/memory backends
├── src/crd.rs         CRD definitions, conversions, informers and the CRD-backed store
├── src/operator.rs    Lease-elected operator: watches, apply/prune, status and leader labels
├── src/api.rs         Axum manager API
├── src/gui.rs         embedded single-page GUI
├── src/main.rs        serve | render | validate | plan | seed | crds | crd-backup | crd-restore
│                      backup | backup-verify | backup-status | restore
├── src/bin/match_operator.rs  cell operator binary
├── deploy/            generated CRDs, least-privilege RBAC, the operator Deployment, scheduled
│                      backups (backup.yaml), alerts (backup-alerts.yaml), NATS and the local demo
│                      ingress controller (ingress-nginx.yaml); scripts/backup-local-lab.sh wires
│                      the backups to a shared PVC for object-storage-free labs
└── examples/          demo ShardBundle JSON files
```

## 💱 Spot ledger service

`LedgerService` renders the spot ledger cell independently of the engine shards: a fixed 3/5-voter
StatefulSet with per-voter PVCs, API/Raft/status Services, PDB, anti-affinity and NetworkPolicy,
plus optional ingestor/dispatcher Deployments and a per-target ingestor Lease/HPA. Each ingestor
renders `--status-addr 0.0.0.0:<apiPort+3>` with Prometheus scrape annotations, `/health`/`/ready`
probes and an observability policy rule for its `ledger_ingest_*` retry/grace/close-only/lag
metrics. The manager exposes `GET/POST /api/v1/ledger-services`, detail/manifests/scale/upgrade/rollback endpoints and
`GET /api/v1/images?ledgerService={name}`, with a **spots** GUI view (`#ledger` remains the stable
link). `spec.consoleHost` adds an
Ingress to the embedded ledger console; the operator rolls stale voters followers-first and waits for
each replacement to become Ready. See [`ledger/README.md`](../ledger/README.md) for the current
ledger contract and [`docs/spot/LEDGER_RAFT_IMPLEMENTATION.md`](../docs/spot/LEDGER_RAFT_IMPLEMENTATION.md)
for the historical blueprint.

## ♾️ Perpetual ledger service

`PerpLedgerService` deploys an isolated-margin perp cell independently of the
spot ledger. It references a dedicated-symbol engine shard through
`spec.markets[].symbol`, a spot `LedgerService` through `spec.spotLedger`, and
renders:

- a `perp-ledger` StatefulSet with an API Service, headless Service, PDB,
  NetworkPolicy and one PVC per voter;
- a `bootstrap` ConfigMap mounted at `/etc/perp/instruments.json`, which the
  elected leader applies idempotently;
- optional `perp-dispatcher`, `perp-ingestor` and `perp-bridge` Deployments;
- one `<service>-mark-<target>` Deployment/Service (live `perp-mark`),
  `<service>-funding-<target>` and `<service>-liquidator-<target>` per declared
  market, with the mark and risk pods admitted to the ledger API by the
  rendered `match-perp-mark`/`match-perp-risk` NetworkPolicy rules.

The manager's product-aware `POST /api/v1/symbols` (`product: spot|perpetual`)
binds a new symbol to the cell's market-data feed, ledger target/market,
mark source and order-system targets in one catalog mutation; the operator
then renders every runtime workload. Perpetual placement requires a dedicated
single-symbol shard.

`PerpLedgerClient` is leader-aware: it follows and caches `leader-addr`, falls back across a member
set and sends the last applied sequence as `min_seq`. The lab runs three voters with `walSync: true`;
scale a cell with `perp-cli add-learner`/`change-membership` and delete a voter gracefully (a force
delete on the same local-path PVC can start the replacement before PID 1 exits and corrupt the WAL).
Each voter also exposes `/health`, `/ready` and `/metrics` on `apiPort + 2`, plus the read-only
embedded `/console/` UI. `spec.readBudget` (`maxInflightReads` default 256,
`maxInflightReadUnits` default 4096, `readUnitsPerSec` default 100000; 0 disables a dimension)
renders `--max-inflight-reads`, `--max-inflight-read-units` and `--read-units-per-sec`; the ledger
returns `RESOURCE_EXHAUSTED` with `retry-after-ms` over budget and exports `perp_read_budget_*`.
The renderer always adds a pod-0-pinned `<name>-console` Service on the
status port; `spec.consoleHost` adds an Ingress in front of it.
The renderer adds HTTP startup/readiness/liveness probes, Prometheus scrape annotations and the
observability NetworkPolicy rule. All perp binaries drain on SIGTERM, so a voter roll does not wait out the grace
period.

The manager API is `GET/POST /api/v1/perp-ledger-services`, with
`GET .../{name}`, `GET .../{name}/manifests`, `POST .../{name}/upgrade|rollback` and
`GET /api/v1/images?perpLedgerService={name}`. The lab manifest
[`deploy/perp-btcusdt.yaml`](./deploy/perp-btcusdt.yaml) creates a complete
BTC/USDT market (dedicated `me-perp-btcusdt` shard, perp ledger, NATS market
data; the shared `orders` BFF and shared terminal carry the perp target):

```sh
kubectl apply -f deploy/perp-btcusdt.yaml
USER_A=103 USER_B=104 SEED=1 ./scripts/perp-mvp-k8s-smoke.sh http://orders.match-eu-1.example
```

The smoke script drives the real BFF: spot seed, collateral deposit, limit and
market fills, a reduce-only close and a withdrawal. The namespace hosts are
`http://terminal.match-eu-1.example/` (shared terminal),
`http://console.match-eu-1.example/` (manager/API),
`http://orders.match-eu-1.example/api/v1/` (shared order BFF) and
`ws://ws-perp-btcusdt.match-eu-1.example/ws` (perp market data).

## 🚚 Delivery futures ledger service

`DeliveryLedgerService` deploys an inverse COIN-M quarterly delivery-futures cell independently of
the spot/perpetual/options ledgers. It declares one collateral `asset` matching the contracts'
`TradingSymbol` base, a spot `LedgerService` escrow (with optional `spotRoutes` for spot ledger
sharding), odd `replicas` (`1..=9`), API/Raft/status ports, WAL/snapshot/read-budget settings,
`contracts` (target/contract ids, optional `engineId`, `currentQuarter`/`nextQuarter` type,
display alias, multiplier/tick/step/bounds, fees, margin tiers, expiry/settlement timestamps and
window flags, status, mark age/deviation limits, `mark { live, mockIndex }`, and administrative
`adminClose`/`adminClosePrice` staging fields), `retiredContracts` history and an optional
`listing` policy. With `listing.enabled` true (and not `dryRun`), the operator materializes
current + next quarter deterministically (last-Friday Mar/Jun/Sep/Dec expiry, monotonic contract
and symbol ids from `epochYear`, dated slugs such as `btcusd-261225`, packed supervisor slots),
rolls aliases on expiry (`BTCUSD_QUARTER` current / `BTCUSD_NEXT_QUARTER` next) and retires the
obsolete generated symbol/deployment/route while retaining the contract binding until the ledger
reports `Delisted`. Static `contracts` remain supported when the planner is absent/disabled.
Existing ledger contract rows are append-only (bootstrap skips existing ids):
CR/projection/BFF rollover is immediate, while the running ledger keeps its first-bootstrap
`displayAlias`/`contractType` until a fresh cell or snapshot rebuild. The delivery ledger hot-syncs
its mounted `contracts.json`, `delivery-mark` reloads contracts by content hash, `delivery-expiry`
consumes `adminClose` directives, and dynamic `OrderSystem.spec.deliveryDiscovery` targets reload
without a restart. The operator renders:

- a delivery-ledger StatefulSet with one PVC per voter, `<name>-headless`/`<name>`/
  `<name>-console`/`<name>-mark` Services (mark listens on 7505), PDB and NetworkPolicy; the
  console Service is pod-0 pinned and `spec.consoleHost` adds its Ingress;
- a `<name>-contracts` ConfigMap with the resolved `contracts.json` bootstrap array (including
  symbol ids, base/quote codes, margin tiers and mock index) mounted read-only at `/etc/delivery`;
- one `<name>-workers` ConfigMap and worker-supervisor Deployment per cell, hosting six children
  (`delivery-dispatcher`, `delivery-ingestor`, `delivery-bridge`, `delivery-mark`,
  `delivery-expiry`, `delivery-liquidator`; no funding worker) with engine targets resolved from
  packed supervisor slots or dedicated leader Services; the delivery ingestor defaults
  `startAtOldest: true` (`--start-at-oldest`) so a new or rotated contract replays retained engine
  events instead of skipping fills before its first tick; the engine NetworkPolicy admits
  `match-delivery-ledger` workers on the gRPC listener and control-plane supervisor `/processes`
  on port `9090` for contracts placed on any shard;
- DeliveryLedgerService status (`phase`, conditions, replicas/readyReplicas, contracts, message,
  previousImage) and one-at-a-time voter rollout. `spec.paused` scales voters and workers to zero.

Contracts run on existing `TradingSymbol`/`SymbolShard`/`SymbolDeployment`/`SymbolRoute` objects
and reference the cell through the fields above. Each contract gets a `MarketDataRegistration`
(`product: delivery`) whose feed prefix matches the engine publisher; the market-data renderer
derives delivery mark sources from the cell and the operator projects one `LiveContract`
(`product: delivery`) with terms, engine/feed gates, ledger binding, grouping and tombstone
retirement. Validation checks the cell, engine placement, asset/base match, unique
target/contract/symbol, spot routes, cross-ledger port conflicts, decimal/fee/margin/bounds
formats, expiry/settlement ordering and (when enabled) the listing calendar/placement shard
(`maxProcessesPerPod >= 2`). The manager exposes `GET/POST /api/v1/delivery-ledger-services`,
`GET/PUT/DELETE /api/v1/delivery-ledger-services/{name}` (typed confirmation on delete),
`/manifests`, `/pause`, `/resume`, `/upgrade`, `/rollback`, `/console/*`,
`POST .../contracts/{contract}/close` (`confirm` plus optional `settlementPrice`/`reason`: stages
`adminClose`/`adminClosePrice` and records `retiredContracts`; the expiry worker atomically
expires orders/cancels conditionals/settles positions/releases holds/margin and delists, then the
operator removes the binding after `Delisted`, drains worker/config/target/MDR/LiveContract and
engine children through a 60 s grace window, and deletes generated CRs while retaining ledger and
retired-contract history) and `GET /api/v1/images?deliveryLedgerService={name}`; the catalog API
counts/snapshots delivery services. The **delivery** GUI view lists cells, voters, contracts
(alias, dated symbol, expiry, status and mark), worker supervisor children, collateral
asset/escrow, phase/conditions, and guarded upgrade/rollback/pause/resume/CR-editor/delete actions
with manifests and console links. `backup --kind delivery-ledger` selects `match-delivery-ledger`
PVCs with `MRDLVSNAP` snapshot files and supports verify/restore drills; a dry-run target kind
remains a follow-up. Catalog bundles include delivery services.

## 📈 Options ledger service

`OptionLedgerService` is the options-cell contract. The reference family is
`OptionUnderlying` → `OptionExpiry` → `OptionSeries`; each series names a
strike/right/multiplier/tick envelope and an engine target.
`OptionLedgerService.spec.contracts` binds one contract id and target to a
series, and `spec.riskPolicy` names an `OptionsRiskPolicy`.

Both placements are supported. A dedicated cell keeps one
`TradingSymbol`/`SymbolShard` per series and a per-contract leader Service. A
packed **supervisor family shard** uses one `SymbolShard` with
`packing.mode: supervisor` and 3 pods to host every contract of an
underlying/capacity bucket (all expiries share the pods); each pod runs one
single-symbol engine process per contract, each contract's Raft group has one
voter on each pod (3 voters), and `processes.json` adds/removes a child without
a pod-template change. The family supervisor allocates unique
slots/ports/`raftIdOffset` ranges and per-contract
`TradingSymbol`/`SymbolDeployment`/`SymbolRoute`; the BFF, options-dispatcher and
options-ingestor use a three-member engine set and follow the contract leader.
The renderer rejects duplicate contract/target/series values and supports
multiple expiries in one supervisor shard; per-contract validation still rejects
duplicate series/contract/target/`symbol_id` values and slot/port collisions.
Large chains split above `maxProcessesPerPod` (production 20 conservative; lab
full-chain profile 100, validator ceiling 128).
The live QQQ cell runs the 82-contract chain in one packed supervisor shard;
multi-book is deferred. Design:
[`OPTIONS_SYSTEM_DESIGN.md`](../docs/options/OPTIONS_SYSTEM_DESIGN.md) §2.2 and
[`OPTIONS_ENGINE_GROUPING.md`](../docs/options/OPTIONS_ENGINE_GROUPING.md). The
renderer emits:

- an options-ledger StatefulSet with API/headless Services (API, Raft and
  status ports), PDB, NetworkPolicy and one PVC per voter; the status port
  serves a read-only `/console/` UI, a pod-0-pinned `<name>-console` Service
  is always rendered, and `spec.consoleHost` adds an Ingress for it;
- a bootstrap ConfigMap with `contracts.json` and `risk-policy.json`; the
  elected leader applies both idempotently (`--bootstrap-contracts` and
  `--bootstrap-risk-policy`);
- one combined `options-worker-supervisor` Deployment in `workers.mode: supervisor`.
  It mounts a ConfigMap with one batched expiry child (per-contract terms in
  `expiry-0.json`), one batched risk child (a repeated `--contract` list) and the
  `dispatcher`, `ingestor` and `bridge` children; each entry names its own binary,
  and the supervisor starts/stops at most `rolloutBatch` changed children per
  reconcile tick and restarts failures with bounded backoff. This replaces the
  former per-component supervisor pods and the standalone dispatcher/ingestor/bridge
  Deployments, so an options cell has one worker pod (plus the pricer). The
  default child count is **5** and does not grow with the chain;
  `spec.workers.contractsPerWorker` optionally shards, the 1,024-child cap is a
  safety net, and `per_contract` remains the fallback (one
  `options-expiry`/`options-risk` Deployment per
  contract plus the singleton workers). Settlement sources come from the
  `OptionExpiry`; risk-close limits come from `OptionLedgerService.spec.workers`;
- one `MarketDataRegistration` per option contract and one per active
  spot/perpetual engine deployment. The operator derives the feed with the same
  `feed::symbol_feed` helper as the engine publisher and the `LiveContract.feed`
  block, probes every pod of the cell's `discovery.k8s` market-data service and
  only reports the cell `Ready` once every contract is registered and every
  symbol meets `discovery.readyQuorum` (default `all`; `majority`, `any` or a
  positive count) with one `history_ready` writer when history is enabled. A discovery-only service stays at one replica,
  and a `SymbolShard` may pin `marketDataNatsUrl`/`marketDataNatsSubjectPrefix`/
  `marketDataStreamBase` for its dynamically registered symbol. In family mode
  each child process gets its own stream base and registration; the
  supervisor's `processes.json` carries the per-child market-data config.

The operator also writes the listing calendar: `OptionExpiry` and
`OptionSeries` move through `Trading → CloseOnly → Expired → Settling →
Settled → Delisted`, and `OptionLedgerService.status.listings` mirrors the
phase per contract. Option-ledger PVCs carry the service labels used by
`backup --kind option-ledger`.

The manager exposes `GET/POST /api/v1/option-ledger-services`, detail/edit/
delete/scale/upgrade/rollback/manifests, `POST .../pause` and `POST .../resume`
endpoints, `GET /api/v1/option-ledger-services/{name}/plan` and
`GET /api/v1/images?optionLedgerService={name}`; the **options** GUI view lists
contracts, workers and phases. Deleting an option ledger is guarded: it requires
a typed name confirmation (`?confirm=<name>` or `X-Confirm-Name`), `spec.paused=true`
(which scales voters and workers to zero), no `OrderSystem` target still pointing
at the cell, and either a fresh verified backup status or an explicit
`?acknowledgeBackup=true` acknowledgement. The read-only `/plan` endpoint previews the next
daily dates, strikes and deterministic contract ids from the additive
`spec.listing` block without writing. The operator materializes the generated
expiry/series/symbol/deployment/route CRs (and, with `placement.shardPerExpiry`,
one `<target>-<YYMMDD>` supervisor shard per date, where `target` is `placement.shard` and
`placement.templateShard` names the clone template; the operator snapshots its spec into
`OptionLedgerService.status.templateShard` while it exists, so the template `SymbolShard` can be
deleted after its own chain retires and future date shards still clone from the snapshot), appends
the ledger binding and publishes `status.chain` (revision, next listing, per-expiry ready/phase) with
`ListingPartial`/`ChainReady` conditions. A paused `OptionLedgerService` freezes listing
materialization and retirement as well as scaling its voters/workers to zero, so shutting down
a paused cell does not recreate chains. The static 12-25 chain is
`quick-options-261225`; `spec.workloadName: quick-options` pins its existing
StatefulSet/Services/PVCs so the catalog rename adopted the live engine data in place, and
generated dates never inherit the pin. Generated bindings use `engineId: 0`
(a valid engine member ordinal and the dispatcher/ingestor cursor namespace);
the replicated `target`/`contract` ids remain the routing keys. It renders `<cell>-targets`,
`<cell>-pricer` and `<system>-options-targets` from the same resolved contract
set; the ledger bootstrap, dispatcher/ingestor target file, pricer and BFF all
reload on a content hash, so a new date needs no rollout. Planner cadence can be
`daily` or `weekly` (`expiryWeekday`), with holiday rollback and retired-date
slot refill. Dates in `spec.listing.retiredDates` are administratively closed
and swept even when the planner is disabled or paused; the manager close
endpoint records that marker after disabling the date. After the ledger
reports the date's contracts terminal (`Delisted`, or `Settled` after the
configured post-settlement delay, with no open orders or positions) and the
retention window elapses, the operator finds the date from its
`matching.io/options-chain[-date]` labels or catalog `OptionSeries`/`OptionExpiry`
references (including unlabeled manifest-owned chains) even when bindings are
already gone, removes the binding, disables routes/deployments, waits for
dispatcher/ingestor targets, BFF targets, feed registrations, worker children
and engine children to drain, then records the date in `spec.listing.retiredDates` (suppressing future
rematerialization) and deletes the generated
`TradingSymbol`/series/expiry/deployment CRs and the date shard once its last
deployment is gone. An empty per-expiry template shard is deleted once its clone spec is retained
in `status.templateShard`. The
supervisor's `--data-retention-days` prunes the retired engine data directory,
and `--retention-seconds` bounds the retired date's PVC window; ledger history
is retained. The private/public
WebSocket design (#49c) is in
[`docs/options/OPTIONS_WEBSOCKETS.md`](../docs/options/OPTIONS_WEBSOCKETS.md):
it adds a JetStream KV listen-key bucket, BFF/market-data configuration and
WebSocket ingress routes, but no new Deployment or CRD. [`deploy/options-qqq.yaml`](./deploy/options-qqq.yaml)
is the QQQ/USD reference cell (82-contract packed `me-qqq-options` supervisor
shard, QQQ reference data, risk policy and options ledger).
[`deploy/options-qqq-pricer.yaml`](./deploy/options-qqq-pricer.yaml) is the
lab's real-data QQQ feed and pricer (it publishes the replicated risk policy and
checkpoint); wire it into the order BFF with `optionsPricerAddr` on each options
target. `backup --kind option-ledger` selects
the cell's PVCs and catalog objects. The shared order BFF carries the options
target (the `order_system/README.md` shape); the terminal's **Options** page
renders the windowed chain, contract/underlying chart, WebSocket book/tape,
margin ticket, add-margin/collateral flow and positions/history panels against
`/options/v1`, the public `/eapi/v1` reads, the shared `/md/ws` and the options
`/private/stream` account/order pushes. The discovery-ready gate, one-at-a-time voter roll,
listing/expiry statuses, option metrics/alerts and `backup --kind option-ledger` are live,
with OrbStack evidence in `scripts/options-orbstack-smoke.sh`.

## 🚀 Quick start

### Minimal OrbStack lab

`deploy/quickstart/` is a self-contained single-node profile for trying spot, perpetual and
options together. The checked-in overlay intentionally renders no scheduled backup CronJobs or
`match-backup-status` ConfigMap: a bare quickstart install shows an explicit **not configured /
no verified backup** warning for quickstart shards and ledger cells, and requires the CLI
backup/verify/drill flow or `deploy/backup.yaml` (with `BACKUP_KIND`/`BACKUP_SHARD` set for the
target) before treating the stack as recoverable. The running OrbStack quickstart lab additionally
has ad-hoc `match-backup-quickstart` and `match-backup-quickstart-status` CronJobs with
`match-backup-quickstart-config`/`-scripts` ConfigMaps in `match-control` publishing
`match-backup-status` in `match-quickstart` for all 11 catalog targets (daily
create/verify/drill/sign/publish, hourly freshness); manager health reports `backup ok 11/11
fresh`. Production should use the object-storage `deploy/backup.yaml` path rather than that
local-PVC wiring. `scripts/quickstart-orbstack.sh` installs the shared CRDs, adds a
`10.96.0.0/24` ServiceCIDR (Kubernetes 1.33+) so it does not depend on the default `/25` having
free addresses, applies the `match-quickstart` namespace and waits for the three engine shards and
the ledgers. It then installs the shared ingress-nginx controller (if needed) and starts a
detached Docker front door (`match-quickstart-frontdoor`) that publishes the **terminal at
[http://127.0.0.1:8080](http://127.0.0.1:8080)**, the **control plane at
[http://127.0.0.1:8099](http://127.0.0.1:8099)** and the **order BFF at
[http://127.0.0.1:18081](http://127.0.0.1:18081)** (API base `/api/v1/`). The Ingress hosts are
`terminal.match-quickstart.example`, `console.match-quickstart.example` and
`orders.match-quickstart.example` in `deploy/quickstart/ingress.yaml`; the front door rewrites
`Host` and `Origin` per listener so same-origin browser mutations pass the manager and
order-system guards. No port-forward shell stays open. The spot, perpetual, delivery and options
ledger tabs link each service to its embedded `/console/` Web UI through the manager. No extra
port-forward is needed.

The profile runs one spot market (GBP/USD), one perpetual (BTC/USDT), BTC/ETH delivery futures
(current + next quarter) and a 20-contract QQQ chain (10 calls + 10 puts, strikes 600-690), with
single-voter ledgers, three small voters per engine shard, one NATS-fed market-data service,
live external mark/pricer inputs (Binance/Bybit/Gate perp mark, Binance spot delivery index and a
Yahoo/CNBC QQQ index), perp funding/liquidation workers and per-cell delivery worker supervisors.
The options cell also carries a `spec.listing` preview
block, so the manager can show the next daily dates/strikes/ids and fail-closed capacity
conflicts before any D1 materialization. A single-node TDengine stores
historical bars; there is no Prometheus/Grafana/Loki stack. The manager and operator are
namespace-scoped, so they do not reconcile a full lab in another namespace.

```bash
./scripts/publish-images.sh --build   # once, or after a source change (single BuildKit bake)
./scripts/quickstart-orbstack.sh
./scripts/quickstart-orbstack.sh status
./scripts/quickstart-orbstack.sh down
```

`publish-images.sh --build` preloads the digest-pinned base images and builds the eight targets in
one `docker buildx bake --load` solve. Pass `--no-forward` (alias `--no-ingress`) to deploy and
exit without starting the ingress front door; `status` reports whether the container is running
and `down` removes it.

Preview the daily chain after the manager is up:

```bash
curl -s 'http://127.0.0.1:8099/api/v1/option-ledger-services/quick-options-ledger/plan?anchor=630.35' | jq
```

The checked-in lab listing enables two daily dates with 21 strikes centered on the live QQQ index
(42 contracts each, 104 contracts/3 expiries including the static chain), one supervisor shard per
date under `maxProcessesPerPod: 64` to stay within the 12 GB OrbStack lab. The static chain is `quick-options-261225` and keeps the
workload name `quick-options`; dates materialized after the naming change get
`quick-options-<YYMMDD>` names; existing `quick-options-261214/15/16` shards keep their names so
their StatefulSets/PVCs are not recreated. The preview fits and the operator materializes each shard. `capacity_exceeded`/`slot_conflict` are reported only when a plan no longer
fits; `scripts/options-daily-rotation.sh live` adds a date and proves zero pod restarts.

`deploy/quickstart/platform.yaml` is covered by `tests/quickstart.rs`, which validates the CR
combination and renders every managed object in CI.

### Full operator and GUI from source

From the repository root:

```bash
cd k8s_control_plane

# Manager GUI + API. The OrbStack demo publishes http://console.match-eu-1.example/;
# a local `cargo run -- serve` uses the default port 8099.
cargo run -- serve

# Same, with a persisted JSON catalog (seeded on first start)
cargo run -- serve --state /tmp/matchengine-k8s-control-plane/catalog.json

# CRD-backed desired state through the Kubernetes API server (never direct etcd)
cargo run -- serve --crd --crd-namespace match-eu-1

# Persist the append-only audit history (JSONL, fsynced per mutation)
cargo run -- serve --crd --crd-namespace match-eu-1 --audit-log /tmp/control-plane-audit.jsonl

# Install the CRDs and least-privilege RBAC
cargo run -- crds | kubectl apply -f -
kubectl apply -f deploy/rbac.yaml

# Run the Lease-elected cell operator (separate binary)
cargo run --bin match-operator -- \
  --namespace match-eu-1 \
  --lease-namespace match-control --lease-name match-engine-operator \
  --profile local

# Export/restore a CRD catalog (pass KUBECONFIG or run in-cluster)
cargo run -- crd-backup --out /tmp/crd-catalog.json
cargo run -- crd-restore --input /tmp/crd-catalog.json

# Executable shard backup with volume snapshots and checksums
cargo run --bin k8s-control-plane -- backup fx-eu-01 \
  --volume-group-snapshot-class fast-ssd-vg \
  --out /tmp/fx-eu-01-backup

# Render a shard (JSON List; kubectl accepts it directly)
cargo run -- render --shard fx-eu-01 --profile local > fx.json
kubectl apply -f fx.json

# Validate the demo catalog or a bundle file
cargo run -- validate
cargo run -- validate --bundle examples/fx-eu-01.json

# Print the operator's next steps for a simulated observation
cargo run -- plan --shard fx-eu-01 --scenario fresh
cargo run -- plan --shard fx-eu-01 --scenario upgrade --wire-version 8

# Regenerate the example bundles
cargo run -- seed --out examples
```

The GUI polls `/api/v1/catalog` and the selected shard every 2 seconds, refreshes the market-data list every sixth tick while either market-data view is active, pauses while a modal is open or the tab is hidden, and shows a `live` / `stale` indicator. The shard table uses the same polling to show `rolling…`, `stopping…` and the rollout banner without a manual refresh. While a containers-mode roll is active, the banner shows a percentage (updated pods / replicas), a progress bar, and separate updated/ready counts; 100% can briefly show `finalizing` until every pod is ready.

The demo catalog contains three shards:

| Shard | Class | Processes | Symbols |
|---|---|---|---|
| `fx-eu-01` | packed | 2 per pod (ports `21001`, `21002`) | `eurusd`, `gbpusd` |
| `fx-eu-02` | packed | 0 (reserved; 4 slots on `21041`–`21044`) | — |
| `me-btcusdt` | dedicated | 1 per pod (port `21001`) | `btcusdt` |

Every shard has four voters. The Raft port is always the HTTP port + 1000. Each process is the
existing single-symbol engine binary; packing does not merge Raft groups.

## 📦 Packaged install and image supply

`k8s_control_plane/deploy/kustomization.yaml` is the control-plane base (CRDs, RBAC, manager
Deployment/Service/NetworkPolicy, operator, Ingresses and the scheduled backup path). The two
overlays add the cell components:

```sh
./scripts/install-control-plane.sh --lab --dry-run      # inspect the merged manifests
./scripts/install-control-plane.sh --lab                # apply the lab overlay
./scripts/publish-images.sh --save                       # versioned docker save tarballs
./scripts/publish-images.sh --load                       # restore them after an image GC
./scripts/publish-images.sh --registry <host> --push --pin   # digest-pinned production patch
./scripts/install-control-plane.sh --production         # needs the patch and real Secrets
```

Because the overlay directories are siblings of `deploy/`, the build uses
`kubectl kustomize --load-restrictor=LoadRestrictionsNone`; CI validates both overlays. The
production overlay uses `deploy/tdengine-ha.yaml` (three dnodes/mnodes, per-dnode PVCs, `REPLICA 3`,
PodDisruptionBudget, NetworkPolicy) and enforces restricted Pod Security on the control-plane
namespace; the lab keeps the single-dnode `local-path` profile. The TDengine image entrypoint
needs root to prepare `/etc/hosts` and the timezone, so its pods run as root with all capabilities
dropped; the bootstrap Job creates the follower mnodes. Backup Secrets are templated as
`*.yaml.example` and wired by `scripts/install-control-plane.sh`; `scripts/backup-local-lab.sh`
remains the lab shortcut.

## 🧩 CRD-backed desired state

The manager has two persistence backends behind the `CatalogStore` abstraction:

- **JSON/memory** (default): `serve` or `serve --state <file>` for the offline demo.
- **CRD**: `serve --crd --crd-namespace <ns>` writes the sixteen desired-state catalog CRs
  (`Cell`, `SymbolShard`, `TradingSymbol`, `SymbolDeployment`, `SymbolRoute`,
  `MarketDataService`, `OrderSystem`, `LedgerService`, `PerpLedgerService`,
  `DeliveryLedgerService`, `OptionUnderlying`, `OptionExpiry`, `OptionSeries`, `OptionsRiskPolicy`,
  `OptionLedgerService`, `TradingTerminal`) through the Kubernetes API server. The
  operator additionally writes `MarketDataRegistration` and the `LiveContract` read model
  (`#53a`/`#53c`, including the per-family `status.group` projection); the manager never writes
  those derived objects. etcd stores them underneath, but
  the manager never opens an etcd connection. The concrete key layout, live inventory and
  size/write guidance are in [`docs/ETCD_STORAGE.md`](../docs/ETCD_STORAGE.md); the
  `LiveContract` design and B1 details are in
  [`docs/CONTRACT_BILLBOARD.md`](../docs/CONTRACT_BILLBOARD.md).

`MarketDataService` is rendered by the operator as a Deployment, Service, PDB, NetworkPolicy,
ConfigMap, optional Ingress and `autoscaling/v2` HPA. The HPA defaults to **minReplicas 1**, maxReplicas from
`spec.replicas` (or `spec.autoscaling.maxReplicas`) and 70% CPU. Apply
`deploy/metrics-server.yaml` for the CPU metric to resolve and the HPAs to scale; the full lab
metrics/logging stack is in [`docs/OBSERVABILITY.md`](../docs/OBSERVABILITY.md). The Deployment uses `maxUnavailable: 0` with one surge pod and a
`preStop` drain, and the operator writes per-symbol readiness, last-frame age, subscribers and
`GAP` counts to status. The
service exposes a fast single-symbol profile (`/ws/<symbol>@<stream>`, 32 streams, exact delivery)
and a terminal multi-symbol profile (`/stream?streams=...`, 1024 streams, 100 ms conflation of
latest-value streams) on the same port; every replica serves every configured symbol. Set
`spec.websocket.fastOnly: true` on shard-local services to render `--fast-only`, which disables
the terminal routes. A global service can span shards by declaring one `feedGroup` per shard with
its own `channel`; the renderer emits one `--aeron-channel` per symbol. `spec.websocket.ingress`
and `tlsSecret` render a `networking.k8s.io/v1` Ingress for terminal `wss://` access. For a
containers-mode shard, the renderer also adds the engine's `--market-data-aeron-*` egress flags and
a memory-backed `/dev/shm`; the engine image must be built with
`--build-arg CARGO_FEATURES=market-data-aeron`. Use `|interface={pod_ip}` in the
`MarketDataService` channel; the renderer expands it to the pod's `POD_IP` for the engine
publication. The market-data **subscriber** args strip the `interface` parameter so Aeron binds
the wildcard address; this lets a shard fast service and the global service both receive the same
group on a single-node lab. Do not hard-code `interface=eth0` on the publisher, which leaves the
Aeron publication backpressured.
Profile A (direct Aeron multicast) is the default. Profile N (direct NATS) is also rendered end
to end through `spec.transport.mode: nats`; the per-pod Aeron bridge remains design-level. HPA
rendering is in place; canary policy and `ServiceMonitor` remain follow-ups, and the live HPA
scale/soak evidence is #39b in `TODO.md`. A read-only history service
(`spec.history.readOnly: true`) is stateless: it serves `/klines`/`/bars` from TDengine and scales
and rolls under its HPA. A writable history writer (`readOnly: false`) still owns TDengine bars
and the `ReadWriteOnce` spool PVC, so the renderer pins it to one `Recreate` replica with an HPA
capped at one (use `spec.history.leasePrefix` plus the `match-marketdata` Lease RBAC for failover).
The quickstart therefore runs the HPA-scaled `quickstart-marketdata` read-only reader (2/2) beside
the single `quickstart-marketdata-history` writer; clients use the reader. The writer adopts the
original spool PVC with `history.spoolClaimName`, and per-symbol Leases gate every bar/gap/state
mutation so a standby instance cannot duplicate historical writes.

Market-data pods are stateless. `POST /api/v1/market-data-services/{name}/upgrade` writes a new
image (and optional release) to the CR; the operator rolls the Deployment with `maxUnavailable: 0`
and one surge pod. The manager checks the target wire version against every source shard before
committing, so an incompatible image is rejected without touching the running service. The
**market data** GUI view exposes an **upgrade** button per service in its terminal and fast
sub-tabs, backed by `GET /api/v1/images?marketDataService={name}`. The **order systems** view uses
the same picker pattern for its single stateless order desk, backed by
`GET /api/v1/images?orderSystem={name}`.

Install the generated CRDs and least-privilege RBAC first:

```sh
cargo run -- crds | kubectl apply -f -
kubectl apply -f deploy/rbac.yaml
```

The manager container must use the `match-manager` ServiceAccount and mount its token:

```yaml
spec:
  serviceAccountName: match-manager
  automountServiceAccountToken: true
```

A manager started with `--crd` and no existing objects seeds the built-in demo catalog unless
`--no-seed` is passed. For a real cluster use `--no-seed` and restore/create objects explicitly.

### Data ownership

| Data | Store |
|---|---|
| Desired state (`TradingSymbol`, `SymbolShard`, `SymbolDeployment`, `SymbolRoute`, `Cell`, `MarketDataService`) | CRDs through the Kubernetes API server; optional `TradingSymbol.spec.marketHours` calendars are validated and rendered into order-system `targets.json` only (not the engine config hash) |
| Status/conditions/leader address | CRD `/status` subresource, rate-limited to one write per object per second |
| Audit/action history | Append-only JSONL file via `--audit-log` (`/data/audit.jsonl` on the manager PVC in the bundled manifests), fsynced per mutation; the in-memory fallback is only for runs without the flag; never etcd |
| Engine WAL/snapshot/order book/events/market data | Engine PVC and feed, never CRDs/etcd |
| Console live snapshots and selected tab | Ephemeral; rebuilt from engine APIs |

The cache is bootstrapped by listing all namespaces and then refreshed by one watcher per kind.
Writes use `resourceVersion` optimistic concurrency; a stale object fails rather than overwriting
a newer one. `crd.rs` deliberately keeps specs compact and rejects the temptation to store rendered
manifests, event data or engine payloads in CRs.

### Backup and restore

`backup` writes one self-verifying bundle: `catalog.json` (all sixteen desired-state catalog CRDs; the derived `LiveContract` read model is not included), `backup.json`
(snapshot names, per-file SHA-256 checksums, restore tests), `SHA256SUMS`, and an optional
externally produced etcd snapshot. It creates a CSI `VolumeGroupSnapshot`, or one `VolumeSnapshot`
per PVC with `--mode volume`, then restores each snapshot into a temporary PVC and hashes every
file through a short-lived pod. `--no-verify` skips that proof and is for emergencies only. Use `--crd-only` when the cluster has
no CSI snapshot support; it still writes and verifies the checksummed CRD/etcd bundle.

```sh
cargo run --bin k8s-control-plane -- backup fx-eu-01 \
  --namespace match-eu-1 \
  --volume-group-snapshot-class fast-ssd-vg \
  --etcd-snapshot /var/backups/etcd-20261117.db \
  --out /var/backups/fx-eu-01-20261117
cargo run --bin k8s-control-plane -- backup-verify --input /var/backups/fx-eu-01-20261117
cargo run --bin k8s-control-plane -- restore --input /var/backups/fx-eu-01-20261117 --drill
```

`restore` verifies the bundle and defaults to a read-only plan. `--apply-crds` merges a selective
CRD subset (`--cell`, `--shard`, `--symbol`, `--market-data-service`, `--order-system`) over the
current catalog without deleting unrelated objects. `--restore-volumes` creates new prefixed PVCs
from the snapshots, verifies recorded checksums, and keeps live `data-*` claims untouched.
`--drill` restores, verifies and deletes temporary PVCs; it never writes CRDs. Apply
`deploy/rbac.yaml` for the `match-backup` ServiceAccount. The bundle includes the etcd snapshot
checksum but does not restore etcd; use the provider's control-plane runbook for that.

`deploy/backup.yaml` is the scheduled path: a daily CronJob creates, verifies, drills, signs and
uploads a bundle through `rclone`, prunes objects older than `BACKUP_RETENTION`, and fails when the
newest bundle or drill is stale. An hourly status CronJob repeats the freshness check from object
storage. Both Jobs publish the verified result to the `match-backup-status` ConfigMap in
`match-control` (`data[<target>]`; set `BACKUP_SHARD` to the target name and `BACKUP_KIND` to
`shard`, `ledger`, `perp-ledger`, `option-ledger` or `delivery-ledger` in `match-backup-config`), which the manager
reads. Object storage holds the bundle and
signed drill records, not the CSI snapshot data; cross-cluster recovery still relies on
storage-level snapshot replication. Create the `match-backup-rclone` and
`match-backup-signing-key` Secrets, edit `match-backup-config`, then apply `deploy/backup.yaml`.
The signing key is a 32-byte HMAC-SHA256 key; each drill writes `<bundle-id>.drill.json` and
`.drill.sig`, and `backup-status` verifies the signature, shard, namespace, bundle checksums and
age limits. `deploy/backup-alerts.yaml` adds Prometheus rules for failed and stale jobs. The
manifest defaults to `BACKUP_MODE: crd-only` because the local lab has no CSI snapshot driver;
switch to `volume`/`volume-group` when one is available. Rebuild the control-plane image after this
change so the upload runtime includes `rclone`.

On the local lab (no object storage), `scripts/backup-local-lab.sh` mounts one shared PVC into
both CronJobs and points `RCLONE_REMOTE` at the mount path; rclone treats a plain path as a local
remote, so the full create/verify/drill/sign/publish/retention path runs end to end. It creates
the two Secrets when they are missing and patches the CronJobs in place; `--uninstall` reverses it.

### Backup view

![Backup tab](../docs/control-plane-backup.png)

The shard **backup** tab and the spot/perpetual/options **Backup** columns report the published
status for each target: newest bundle id/age/volumes/catalog checksum, newest signed drill
(kind/age/signer), configured age limits, and the reason list when stale. The API is
`GET /api/v1/backup-status?kind=<shard|ledger|perp-ledger|option-ledger|delivery-ledger>&name=<target>`
(legacy `?shard=<name>` remains supported) and returns `kind`, `name`, `shard` (name alias),
`configured`, `status`, `ok`, `message`, `reasons`, `bundle`, `drill`, `source` and age limits.
The ledger **details** button opens the shared backup modal with bundle/drill/stale details and
read-only links to `/api/v1/backup/runbook` (and `?doc=recovery`), plus copyable backup/verify/
drill/status CLI snippets. The manager never triggers backup Jobs from the console.
`not-configured` means no status record has been published for that target; the GUI shows an
explicit warning explaining that the target has no scheduled backups (as with a bare quickstart
overlay). The shard
detail's upgrade gate still uses the shard record for `lastBackupAt`, so a stop-the-world upgrade
requires a real verified bundle newer than 24 hours. Stateless market-data/order-system/terminal
services carry no ledger PVC; their CRDs are captured by the catalog in every bundle (TDengine
history has its own backup path).

Older `crd-backup` / `crd-restore` commands remain available for a catalog-only export. Audit and
engine/ledger PVC data are separate. Restore order is: CRs first, then workloads, then PVCs/engine
or ledger recovery.

## 📈 Lab observability UI

The reference lab runs metrics-server for HPA CPU plus a small Prometheus,
Grafana and Loki stack; see [`docs/OBSERVABILITY.md`](../docs/OBSERVABILITY.md)
for installation and the HPA scale verification.

![Grafana lab observability dashboard](../docs/grafana-observability.png)

![Prometheus target health](../docs/prometheus-targets.png)

![Prometheus alert rules](../docs/prometheus-alerts.png)

## ☸️ Cell operator

`match-operator` is the Lease-elected reconciler for a cell. It watches the seventeen control-plane CRDs plus the auxiliary `MarketDataRegistration` CRD, projects the `LiveContract` read model from the catalog and observations, renders
each shard with the same deterministic renderer as the manager, and reconciles the result:

- **Lease election** — `coordination.k8s.io/v1` Lease, default
  `match-control/match-engine-operator`; renews every 5s with a 15s duration. A non-holder waits
  and only reconciles after acquiring the Lease. Ownership is a write fence: losing the Lease
  cancels the in-flight reconcile, and every mutation checks the fence before applying.
- **Apply** — server-side apply of the desired ConfigMap, Services, PodDisruptionBudget,
  NetworkPolicy and StatefulSet, with field manager `match-engine-operator`. A `LedgerService`
  renders its voter StatefulSet, API/Raft/status Services, a pinned `<name>-console` status
  Service, PDB, NetworkPolicy and optional ingestor/dispatcher Deployments; `spec.consoleHost`
  adds an Ingress to the embedded ledger console, and the operator rolls stale voters one at a
  time, followers first.
- **Prune** — managed objects labeled `app.kubernetes.io/managed-by=match-engine-operator` that are
  not desired are deleted. Shard render failures are treated as unsafe and their objects are
  not pruned. PVCs are never deleted by the operator.
- **Leader Service labels** — for a dedicated shard, the pod whose engine reports leadership gets
  `matching.io/role=leader`; all other pods have that label removed. The rendered
  `<shard>-leader` Service selects it and exposes both the HTTP API and the gRPC listener
  (`httpPort + 1000`) used by the ledger ingestor and dispatcher. If there is no leader, the label
  is removed.
- **Observation** — catalog-wide pod probes share one HTTP client and run with a concurrency cap
  of 32 and a 10 s total budget; probes still outstanding at the deadline fall back to the
  unready/Pending shape until the next reconcile instead of delaying unrelated workloads.
- **Status and routes** — probes each pod's `/health`, then writes `SymbolShard`,
  `SymbolDeployment`, `TradingSymbol` and `SymbolRoute` status through the `/status` subresource:
  phase, readiness, leader pod/address, applied index/lag, conditions and
  `observedGeneration`. The route only publishes `leaderAddr` when the deployment is ready.

```sh
# Local run; watches one namespace and uses a local Lease.
cargo run --bin match-operator -- \
  --namespace match-eu-1 \
  --lease-namespace match-control --lease-name match-engine-operator \
  --profile local --resync-seconds 10

# Deploy two replicas (Lease handover); install CRDs/RBAC first.
kubectl apply -f deploy/operator.yaml
kubectl -n match-control get lease match-engine-operator
kubectl -n match-control logs deploy/match-operator --tail=20
```

`--dry-run` logs desired counts without applying, pruning, labeling or writing status.
`--namespace` scopes CRD/workload lists and pruning to one namespace; omit it for a cell-wide
operator.

The operator also drives the engine lifecycle once the workload exists:

- **Bootstrap and configuration** — when every pod for a deployment reports healthy and has the
  process container, it calls `/init` with the four pod endpoints if the Raft group is empty,
  adds missing learners, changes membership to the desired voter set, and applies
  `ConfigureSymbol` on the leader. A route publishes `leaderAddr` only after the applied symbol
  config matches the desired `TradingSymbol`.
- **Shard rolls** — for both containers and supervisor shards, it compares each pod's
  `controller-revision-hash` with the StatefulSet `updateRevision`, replaces non-running (for
  example Pending) pods first, and only deletes a running pod after checking that every process it
  hosts retains a healthy Raft quorum. In supervisor mode every active child on the pod must remain
  quorate and both child deployments must be ready before the next deletion. A leader pod is
  transferred only when its removal is already quorum-safe; the deletion happens on the next
  reconcile. Before deleting the next pod it also waits for any in-flight rollout pod to disappear
  and for every already-replaced pod to become `Ready`; a terminating pod still counts as healthy
  in the observation, so without that gate one reconcile could take two voters down. The roll
  trigger is the pod revision/image comparison, not `status.currentRevision`: with
  `updateStrategy: OnDelete` the StatefulSet controller can briefly report `currentRevision` equal
  to `updateRevision` while every pod still runs the old template. This handles image/resource
  changes as well as adding, removing and re-adding containers without a bootstrap deadlock.
- **Failed-voter recovery and resource escalation** — ledger voter pods (spot, perp and
  options) are rendered with a safe memory floor (`256Mi` request / `1Gi` limit). If a voter
  container reports `OOMKilled`, the operator patches the CR's `spec.resources` (doubling the
  memory limit up to `8Gi`, request at least 1/4 of the limit) and persists it before rendering,
  so a low explicit CR value cannot revert a manual `1Gi` patch. Failed/stale voter pods are
  deleted and recreated even when the cell is not fully ready; replicas that are `CrashLoopBackOff`
  after two restarts are also recreated. `SymbolShard` rollout decisions do the same for a failed
  target-revision pod, and a failed stale pod is replaced without waiting for quorum-safe removal.
- **Fast termination** — the engine binary handles SIGTERM/SIGINT as PID 1, so a containers-mode
  pod drains immediately instead of waiting for Kubernetes' 60-second grace period and SIGKILL.
- **Retention** — orphaned shard PVCs are labeled and annotated with
  `matching.io/retain-until`; the operator deletes them after `--retention-seconds` (the quickstart
  uses `604800`, seven days, for its daily option date shards, or marks `manual` when zero) and
  clears the marker if the shard returns.
- **PVC labels** — the StatefulSet's `volumeClaimTemplates` deliberately carries no labels because
  that field is immutable on an existing StatefulSet; the operator labels each shard PVC after
  creation with `matching.io/shard`, `matching.io/cell` and the placement labels used by retention
  and the GUI. This is what lets an existing fleet be adopted without recreating its storage.
- **Adopted StatefulSet migration** — objects created with `kubectl apply` keep
  `kubectl-client-side-apply` ownership of list entries such as containers. If server-side apply
  fails validation while removing a container, the operator retries that StatefulSet with a merge
  patch, which replaces the container array as a whole. This is the path that makes stopping one
  symbol in a packed containers shard work after a brownfield adoption.
- **Release compatibility** — the operator annotates each pod with the applied wire/snapshot
  versions. Before an image change in a containers shard it compares that release with
  `SymbolShard.spec.release`; an incompatible roll is blocked in `status.releaseBlock` rather than
  mixing peers. Same-version rolls and targets with `mixedVersionSafe: true` proceed.
- **Migration** — a `Shadow` deployment with a non-overlapping `raftIdOffset` is added to the
  source leader as a learner; after catch-up the operator changes membership, switches the route,
  activates the target and drains the source. Route `state: Rollback` reverses the process.
- **Order systems** — stateless `OrderSystem` shards are rendered as
  Deployment/Service/PDB/Ingress/HPA. The HPA floor is one replica and its ceiling derives from
  `spec.replicas` unless `spec.autoscaling` overrides it; the Deployment omits `spec.replicas`
  while running so the HPA owns it and sets zero only while paused. An image change rolls each user
  shard with `maxUnavailable: 0` and one surge pod. No Raft quorum or leader transfer is involved.
  Targets can be **spot** (`ledgerAddr`/`ledgerTarget`), **perpetual**
  (`perpLedgerAddr`/`perpInstrument`/`perpTarget`) or **options**
  (`optionsLedgerAddr`/`optionsContract`/`optionsTarget`/`optionsUnderlying`, with optional
  `optionsPricerAddr`/`marketDataAddr`), so one order-system deployment carries all three
  products. `requireLedger` validates the matching pair per product. The perpetual path includes
  the ledger foundation, BFF multi-ledger path, dispatcher/ingestor, position/margin core, bridge,
  index/mark service, funding producer and liquidation/insurance/ADL. **Options V1 is complete**
  ([design](../docs/options/OPTIONS_SYSTEM_DESIGN.md),
  [condensed survey](../docs/options/OPTIONS_SYSTEM_SURVEY.md)); #46g's P2 read-budget residual is complete
  (user-range routing and D19 remain deferred/postponed).

The operator ServiceAccount needs `pods/delete`, PVC list/patch/delete, and CR `patch`/`update` in
addition to list/watch; `deploy/rbac.yaml` includes them. The manager ServiceAccount additionally
gets read-only `nodes`/`pods`/`apps/deployments` `get,list` for the upgrade image inventory and
live plan/dry-run observations. `--dry-run` skips
bootstrap, rollout, retention, migration, status and label actions.

**Runtime symbol discovery.** `MarketDataService.spec.discovery.k8s: true` publishes a symbol later
without a market-data rollout. The operations plan (or a family supervisor) creates a
`MarketDataRegistration` CR per engine/contract; Kubernetes stores it in etcd, and the
market-data Deployment lists it read-only through the API server (`--discovery-k8s`,
`--discovery-cell`, `--discovery-k8s-namespace`). `--discovery-state` persists the accepted
registration set so a restarted replica can preload it before the API watch reconnects; the CRs
remain authoritative. The operator probes each pod of the service (not one ClusterIP endpoint) and
gates a contract on `discovery.readyQuorum` distinct ready replicas, plus at least one writer
reporting `history_ready` when history is enabled and not read-only. The renderer mounts the `match-marketdata`
service-account token and renders a read-only Role/RoleBinding plus the API-server egress rule
(`discovery.apiCidr`/`apiPorts`, default `0.0.0.0/0:443` on this lab CNI). `deploy/crds.yaml`
defines the CRD; `deploy/rbac.yaml` has the shared-lab read Role and gives the operator identity
create/update/delete on registrations for the operations plan, while `match-marketdata` stays
read-only. The operator renders one registration per option contract and one per active
spot/perpetual deployment (#53b); a discovery-enabled service renders no static `--symbol`/feed
args, so a new spot/perp contract appears without a market-data rollout. The normalized
`LiveContract` projection is the [#53 billboard](../docs/CONTRACT_BILLBOARD.md) (B1/#53a,
B2/#53b, the B3/#53c group projection and the B4/#53d settlement/tombstone gates landed).
Deleting a CR retires the live feed and keeps its ledger history; the read model is tombstoned
and later pruned. The manager console's **live symbols** tab reads the service's own
`/discovery/status`, `/ready` and `/metrics` through
`GET /api/v1/market-data-services/{name}/symbols`, so it shows discovered contracts that are not
yet reflected in the CR status. The response labels synthetic stream owners (`!index`,
`!optionsymbol`, options underlyings, all-market aggregates) and excludes them from the
tradable-symbol denominators, populates per-symbol `streams`/`subscribers` from `/ready` with a
`/metrics` fallback, returns an enriched top-level `quarantined` list (reason, attempts, next
retry and `age_ms`), discovery `counters` and `partialErrors` (failed endpoints, unhealthy tasks,
degraded history writer or disconnected discovery transport), and a `summary` with total,
tradable, ready, history-ready, synthetic and subscriber counts. The GUI renders the quarantine
list and discovery counters, surfaces partial errors as a warning, labels pseudo streams, and
provides search, state filters and paged rows instead of a 150-row table.

## 🛠️ Manager API

| Method | Path | Description |
|---|---|---|
| `GET` | `/` | embedded GUI |
| `GET` | `/api/v1/health` | catalog counts, validation summary and readiness components: validation, Kubernetes API reachability, all 17 CRD watches, operator Lease holder/heartbeat/last successful reconcile, backup freshness and links (operator metrics, validation, runbook) |
| `GET` | `/api/v1/ready` | same snapshot as `/api/v1/health`; returns `200` when ready and `503` when a fatal component is degraded (used by the manager readiness probe) |
| `GET` | `/api/v1/operator/metrics` | proxy to the operator Prometheus endpoint (`match-operator-metrics`/`quickstart-operator-metrics` Service), returning `503` with a typed error when unreachable |
| `GET` | `/api/v1/logs?pod={pod}&namespace={ns}&container={c}&tail=200` | bounded tail of one pod's logs through the Kubernetes API (CRD-backed manager; GUI process **logs** button) |
| `GET` | `/api/v1/operations`, `/{id}`, `/{id}/events` | mutation operation resources (state, method/path, requestId, idempotency key, status, result/error) and an SSE stream of operation updates |
| `GET` | `/api/v1/search?q={text}&limit=10` | grouped global search hits across shards, symbols, market-data, order systems, spot ledgers, perps, delivery futures, options, terminals and recent audit entries; powers the GUI search palette |
| — | list query parameters | every list endpoint accepts `q`, `phase`, `state`, `family`, `expiry`, `group`/`groupBy`, `limit`, `offset`, `page`, `pageSize` and returns `items`, `total`, `offset`, `limit`, `hasMore`, `nextOffset`, `groups` |
| — | mutation headers | every manager API mutation records an operation (`X-Operation-ID` response header); `Idempotency-Key` replays identical requests (`Idempotency-Replayed: true`) and rejects body/path reuse with `409 idempotency_key_conflict`; `If-Match`, `X-Resource-Version` or `?resourceVersion=` reject stale writes with `409 resource_version_conflict`; detail responses include `resourceVersion` |
| `GET` | `/api/v1/catalog` | full catalog plus validation report and the internal-symbol → display-label map (`symbolLabels`) |
| `GET` | `/api/v1/backup-status?kind={shard\|ledger\|perp-ledger\|option-ledger\|delivery-ledger}&name={target}` | newest bundle and signed drill published by the backup/status Jobs, with kind/name, ages, limits, stale reasons and source; legacy `?shard={name}` works; not-configured responses warn that the target has no scheduled backups |
| `GET` | `/api/v1/backup/runbook` | read-only backup/restore runbook Markdown (`?doc=recovery` serves `docs/RAFT_BACKUP_RESTORE.md`) linked from backup views |
| `GET` | `/api/v1/images?shard={name}`, `?marketDataService={name}` or `?orderSystem={name}` | selectable images from `Node.status.images` and running engine/market-data/order-system pods, merged with catalog references; marks the configured (`current`) and running (`runningHere`) image |
| `POST` | `/api/v1/dry-run` | read-only candidate change dry-run: `{kind, name, action, spec?|patch?|image?/release?|replicas?|minReplicas?/maxReplicas?, livePlan?}` validates the candidate catalog, renders the target manifests, returns `catalogDiff`, `manifestDiff`, `rendered`, `capacity` and an optional live `livePlan`; never mutates the catalog, applies objects or writes audit rows |
| `GET/POST` | `/api/v1/market-data-services` | list or upsert a `MarketDataService` desired-state object (feed groups, transport profile, image/release, replicas and WebSocket settings) |
| `GET/PUT/DELETE` | `/api/v1/market-data-services/{name}` | service detail with the WebSocket endpoint and scoped validation; `PUT` edits the spec (preserving image/release), `DELETE ?confirm={name}` removes desired state with audit |
| `GET` | `/api/v1/option-ledger-services/{name}/contracts` | server-side contract explorer: `q`, `expiry`, `phase`, paging and per-expiry group counts/phase summary plus chain/conditions |
| `GET` | `/api/v1/market-data-services/{name}/manifests` | read-only rendered Deployment/Service/PDB/NetworkPolicy/ConfigMap/Ingress/HPA list |
| `GET` | `/api/v1/market-data-services/{name}/symbols` | live symbol monitor: the service's `/discovery/status`, `/ready` and `/metrics`, merged into static/discovered/synthetic rows with feed-ready, history-ready, frame age, subscribers/streams and quarantine reasons, plus top-level `quarantined`, `counters`, `partialErrors` and `summary` (GUI **live symbols** tab) |
| `GET/POST` | `/api/v1/market-data-services/{name}/plan` | read-only reconcile plan; GET defaults to the live observation (Deployment/pods + `/ready` + `/metrics` + CR status) and counts dynamic discovery symbols, `?scenario=…` selects the secondary synthetic simulator; POST accepts an explicit `observation` or uses live/scenario; returns `observationSource`/`observationOrigin`/`observationWarnings` |
| `POST` | `/api/v1/market-data-services/{name}/upgrade` | write `spec.image` and optional `spec.release` to a market-data service; validates the source-shard wire version and lets the operator roll the stateless Deployment |
| `GET/POST` | `/api/v1/order-systems` | list or upsert an `OrderSystem`; `spec.shards` ranges are capacity metadata and `spec.targets` lists every engine symbol the stateless desk may trade, as spot (`ledgerAddr`) or perpetual (`perpLedgerAddr`) targets |
| `GET/PUT/DELETE` | `/api/v1/order-systems/{name}` | order-system detail with the single service/URL, capacity ranges and scoped validation; `PUT` updates the spec with candidate validation/audit, `DELETE ?confirm={name}` removes desired state |
| `GET` | `/api/v1/order-systems/{name}/manifests` | rendered ConfigMap, one Deployment/Service/PDB/HPA, and a base-host Ingress plus per-shard alias Ingresses |
| — | `http://<spec.ingress>/` | the order BFF API base; the manager **order systems** table shows it and does not proxy order entry |
| `POST` | `/api/v1/order-systems/{name}/upgrade` | write a new `spec.image`; the GUI picker is backed by `GET /api/v1/images?orderSystem={name}`, and the operator rolls one stateless Deployment with `maxUnavailable: 0` and one surge pod |
| `POST` | `/api/v1/order-systems/{name}/start`, `/pause` | resume the configured replica floor/HPA or scale the stateless order shards to zero; the GUI requires typed confirmation in the guarded-action modal |
| `GET/POST` | `/api/v1/ledger-services`, `/api/v1/perp-ledger-services`, `/api/v1/option-ledger-services` | list or create a spot/perpetual/options ledger cell (detail, manifests, plan and console proxy siblings) |
| `GET/PUT/DELETE` | `/api/v1/ledger-services/{name}`, `/api/v1/perp-ledger-services/{name}`, `/api/v1/option-ledger-services/{name}` | detail, validated spec update and guarded delete; spot ledger deletion refuses while referenced by a perp/option ledger, and option-ledger delete keeps its pause/backup guards |
| `GET/PUT/DELETE` | `/api/v1/trading-terminals/{name}` | detail, validated spec update and guarded delete |
| `POST` | `/api/v1/ledger-services/{name}/scale`, `/upgrade`, `/rollback` | scale (spot membership remains manual), roll a new image, or restore the previous image recorded by the last upgrade (reversible swap) |
| `POST` | `/api/v1/perp-ledger-services/{name}/upgrade`, `/rollback`; `/api/v1/trading-terminals/{name}/upgrade`, `/rollback` | roll a new image or swap back to the recorded previous image; option-ledger upgrade/rollback also manages its wire/snapshot release |
| `POST` | `/api/v1/option-ledger-services/{name}/pause`, `/resume`, `/scale`, `/upgrade`, `/rollback` | pause scales options voters and workers to zero; resume restores them; scale/upgrade/rollback reject paused cells and mark the cell Pending |
| `POST` | `/api/v1/option-ledger-services/{name}/chains/{date}/close` | administratively close a generated options date (`{"confirm":"<date>","settlementPrice":"<optional>"}`): records `spec.listing.retiredDates`, disables routes, marks the `OptionExpiry` `adminClose` so the expiry worker runs atomic `AdminCloseContract` (expires open orders, releases holds/margin, settles positions, delists), and the operator waits for ledger `Delisted` before removing bindings/deployments and deleting generated CRs/shard while retaining ledger history |
| `POST` | `/api/v1/delivery-ledger-services/{name}/contracts/{contract}/close` | administratively close a delivery contract (`{"confirm":"<contract>","settlementPrice":"<optional>","reason":"<optional>"}`): stages `adminClose`/`adminClosePrice` and `spec.retiredContracts`, the expiry worker runs atomic `AdminCloseContract` (expires/cancels orders and conditionals, releases holds/margin, settles positions, delists), then the operator removes the binding after `Delisted`, drains workers/configs/targets/registrations/engine children for 60 s, deletes generated CRs and retains ledger history |
| `DELETE` | `/api/v1/option-ledger-services/{name}?confirm={name}&acknowledgeBackup=true` | guarded delete: requires matching typed confirmation, paused cell, no referencing order-system options target, and fresh verified backup status or explicit backup/data-loss acknowledgement |
| `GET` | `/api/v1/shards` | shard list with per-pod CPU/memory requests, `slots`, `freeSlots`, phase and paused state |
| `POST` | `/api/v1/shards` | reserve an empty shard from a `SymbolShard` body; validation is scoped to newly introduced candidate issues so unrelated pre-existing errors do not block reservation |
| `GET/PUT/DELETE` | `/api/v1/shards/{name}` | detail (with `resourceVersion`), validated spec update, and guarded delete (`?confirm={name}`, `retainStorage` defaults true, delegates to the idle-shard drop guard) |
| `POST` | `/api/v1/shards/{name}/upgrade` | write `spec.image` and `spec.release` to a shard; rejects incompatible releases and per-deployment image overrides; the operator performs the one-pod-at-a-time roll |
| `POST` | `/api/v1/shards/{name}/drop` | drop an idle shard; for a materialized shard `retainStorage` (default `true`) keeps the PVCs so it can be brought up again, `false` deletes them; a reserved never-materialized shard reports no `pvcs` and emits no storage step |
| `POST` | `/api/v1/shards/{name}/pause`, `/resume` | pause or resume operator membership/image mutations for one shard; pausing leaves running pods in place (shut down symbols to make the shard `Reserved`), while resuming lets the operator reconcile and roll the shard |
| `GET` | `/api/v1/shards/{name}` | shard detail, deployments, symbols, routes, status-derived observation (`observationSource` is `live`; `?scenario=…` explicitly requests a simulated demo/preview observation), `slots`/`freeSlots`/`empty`, a shard-scoped `shardValidation`, and per-process `engineConsoles` (`pod`/`podName`/`leaderAddr` from CR status, `url` and `proxyUrl`) |
| `GET/POST` | `/api/v1/shards/{name}/processes/{symbol}/pods/{pod}/console/*` | reverse proxy to that engine's `/console/` assets, JSON APIs and guarded actions; `/init`, `/write`, `/read` and Raft RPCs are never reachable |
| `GET` | `/api/v1/shards/{name}/manifests` | rendered `v1/List`; `?profile=local\|production` |
| `GET` | `/api/v1/shards/{name}/plan` | read-only reconcile plan; default uses the live observation (Kubernetes pods + engine `/health`/`/metrics`/`/pretrade/status` probes + CR status + backup timestamp via the `kubernetes` origin, or CR status in offline stores), `?scenario=…` selects the secondary synthetic simulator; response includes `observation`, `observationSource`/`observationOrigin`/`observationWarnings` and `observedAt` |
| `POST` | `/api/v1/shards/{name}/plan` | plan for an explicit `observation` (`observationSource: explicit`), `scenario`, or the default live observation, plus `targetImage`/`targetRelease` |
| `POST` | `/api/v1/shards/{name}/simulate` | patch route/deployment status from a scenario (JSON/memory demo only; CRD mode returns `409 simulate_live_mode` and the GUI hides the button) |
| `GET` | `/api/v1/symbols` | symbols with their deployment, shard and validation |
| `POST` | `/api/v1/symbols` | create a symbol; bind it to `shard`, or auto-place in `cell`; `allowRestart` defaults to `false`; optional `product: spot\|perpetual` binds feed, ledger target/market, mark source and order-system targets (dedicated single-symbol or packed supervisor shard required) |
| `PUT` | `/api/v1/symbols/{name}/market-hours` | set or clear the optional `TradingSymbol.spec.marketHours` calendar (`{"marketHours": {…}}` or `null`); validates timezone/weekdays/holidays/early closes and leaves the engine config hash unchanged; the operator renders it into order-system `targets.json` |
| `POST` | `/api/v1/symbols/{symbol}/migrate` | create a shadow deployment in `targetShard` and return the migration plan; the target must be zero-impact unless `allowRestart` |
| `POST` | `/api/v1/symbols/{symbol}/shutdown` | gracefully stop one engine; mark its deployment/route `Disabled`, retain data and slot; a non-empty containers shard needs `allowRestart` |
| `POST` | `/api/v1/symbols/{symbol}/start` | re-enable a disabled engine from its retained data/slot; supervisor starts only that child; same `allowRestart` guard |
| `GET` | `/api/v1/validate` | catalog validation report as JSON and text |
| `POST` | `/api/v1/bundles` | validate and upsert a `ShardBundle` |
| `GET` | `/api/v1/audit` | filtered, paginated audit history: `actor`, `action`, `target`, `q`, `requestId`, `operationId`, `approvalId`, `from`/`to` (Unix seconds), `limit` (1–500), `offset`; returns `items`, `total`, `offset`, `limit`, `hasMore`, `nextOffset`, `persistent` |
| `GET` | `/api/v1/audit/export` | export the same filtered audit history as `csv` (default), `jsonl`/`ndjson` or `json` (`?format=`) |

The embedded GUI exposes expandable field-level validation issues, a clickable validation
drawer, a health/readiness modal, conditions/`observedGeneration` and pod-log views, a global
search palette (`⌘K`/`Ctrl+K`), a server-backed options contract explorer and a guarded CR JSON
editor with a diff preview for every service family. Manager API framework rejections (malformed
JSON, wrong Content-Type, extractor errors, unknown routes and wrong methods) use the same
`error`/`message`/`requestId`/`issues` JSON envelope as handler errors.

### Create a symbol, reserve a shard, migrate

The demo catalog includes `fx-eu-02`, a reserved packed shard with four slots on ports
`21041`–`21044` and no processes. The GUI exposes **+ symbol** and **+ shard**; the same operations
are available over HTTP.

Reserve an empty shard:

```bash
curl -s -X POST http://console.match-eu-1.example/api/v1/shards \
  -H 'content-type: application/json' -d '{
  "name": "fx-eu-03",
  "namespace": "match-eu-1",
  "spec": {
    "cell": "eu-1",
    "environment": "prod",
    "class": "Packed",
    "replicas": 4,
    "packing": { "mode": "containers", "maxProcessesPerPod": 4 },
    "image": "matchengine-raft:k8s-nonroot",
    "storage": { "className": "local-path", "size": "2Gi" },
    "defaultProcessResources": {
      "requests": { "cpu": "250m", "memory": "512Mi" },
      "limits": { "cpu": "1", "memory": "1Gi" }
    },
    "network": { "httpBasePort": 21061 }
  }
}'
```

Place a new symbol on the reserved shard (slot 0, HTTP `21041`):

```bash
curl -s -X POST http://console.match-eu-1.example/api/v1/symbols \
  -H 'content-type: application/json' -d '{
  "shard": "fx-eu-02",
  "symbol": {
    "name": "usdjpy",
    "namespace": "",
    "spec": {
      "symbolId": 10,
      "base": { "code": "USD", "class": "fiat", "decimals": 2 },
      "quote": { "code": "JPY", "class": "fiat", "decimals": 0 },
      "priceDecimals": 3,
      "priceTick": "0.001",
      "baseLot": "0.01",
      "feeAssetPolicy": "received",
      "stp": "off",
      "owner": "fx-team",
      "generation": 1
    }
  }
}'
```

Omit `shard` and supply `cell` to auto-place; the manager chooses the most packed shard with a
free slot. Naming a reserved shard explicitly is how a new or migrated symbol consumes the
reservation.

Prepare a migration from `fx-eu-01` to the reserved shard:

```bash
curl -s -X POST http://console.match-eu-1.example/api/v1/symbols/eurusd/migrate \
  -H 'content-type: application/json' -d '{"targetShard":"fx-eu-02"}'
```

This creates `eurusd-shadow` in the target shard with `desiredState: Shadow`; the source route
stays active. The returned plan covers applying the target shard, `/init` on the target, adding
the target pod/port pairs as learners, catch-up, membership change, route cutover and draining the
source. Data movement is the engine's Raft learner catch-up, not a manager copy.

All three mutations validate the whole candidate catalog before committing. The demo does not
apply Kubernetes objects or call the engine; the operator materializes the rendered shard and
executes the plan.

### Zero-impact additions

A pod's container list is immutable. Adding a container in **containers** mode changes the
StatefulSet pod template, so the operator must recreate every pod in the shard. That restarts
every hosted engine one voter at a time; quorum stays at 3/4 and the PVC keeps the data, but it is
not a no-restart operation. The manager therefore rejects an addition to a non-empty
containers-mode shard with `409 restart_required`. Auto-placement skips those shards by default.

Use **supervisor** mode for zero-impact additions. A supervisor shard runs one supervisor
container per pod; the symbol list is the `processes.json` entry in the shard ConfigMap. Adding a
symbol updates that ConfigMap only: the supervisor starts the new child on each pod, while every
existing child keeps its PID, listener and data directory. The StatefulSet pod template does not
change, so no pod is recreated. New packed shards created through the GUI default to supervisor
mode. An empty containers shard is zero-impact only for its *first* symbol; later additions to it
are treated like any other non-empty containers shard.

**Options supervisor family shards.** The live QQQ cell exercises the same supervisor mode for an
option chain: one 3-pod packed shard hosts one single-symbol engine process per contract per pod,
one voter per contract group per pod, and `processes.json` for dynamic strike add/remove. The shard
has per-contract slot/port/`raftIdOffset` allocation and a member-set target for the
BFF/dispatcher/ingestor. The 82-contract `qqq-261225` chain runs in one shard; the dynamic target
catalog (S3) is live and carries a LiveContract-derived `catalogRevision`, a `groups` array and
per-target group/phase/chain revision (#53c). The S4 readiness/add/remove/one-pod roll drills
are live: `scripts/options-supervisor-drills.sh all` (or `readiness|add|remove|roll`) adds a
temporary contract, drains it and replaces one pod at a time while asserting per-contract quorum
and `LiveContract` readiness. The S5 phase rotates a live expiry with
`scripts/options-expiry-rotation-drills.sh add`, proves a failed rotation is fail-closed and rolls
it back; both scripts pass on the quickstart cell. Dedicated shards stay available for
hot/single contracts and multi-book is deferred. Design:
[`OPTIONS_SYSTEM_DESIGN.md`](../docs/options/OPTIONS_SYSTEM_DESIGN.md) §2.2 and
[`OPTIONS_ENGINE_GROUPING.md`](../docs/options/OPTIONS_ENGINE_GROUPING.md).

```bash
# Reserve a supervisor shard (the GUI's + shard form does this by default).
curl -s -X POST http://console.match-eu-1.example/api/v1/shards \
  -H 'content-type: application/json' -d '{
  "name": "fx-sup-01", "namespace": "match-eu-1",
  "spec": {
    "cell": "eu-1", "class": "Packed", "replicas": 4,
    "packing": { "mode": "supervisor", "maxProcessesPerPod": 4 },
    "image": "matchengine-raft:k8s-nonroot",
    "storage": { "className": "local-path", "size": "2Gi" },
    "defaultProcessResources": {
      "requests": { "cpu": "500m", "memory": "1Gi" },
      "limits": { "cpu": "2", "memory": "4Gi" }
    },
    "network": { "httpBasePort": 21101 }
  }
}'

# Both placements are zero-impact; the supervisor starts a child without a pod restart.
curl -s -X POST http://console.match-eu-1.example/api/v1/symbols \
  -H 'content-type: application/json' -d '{ "shard": "fx-sup-01", "symbol": { ... } }'
curl -s -X POST http://console.match-eu-1.example/api/v1/symbols \
  -H 'content-type: application/json' -d '{ "shard": "fx-sup-01", "symbol": { ... } }'
```

To deliberately add a container to a **non-empty containers** shard, opt in explicitly:

```bash
curl -s -X POST http://console.match-eu-1.example/api/v1/symbols \
  -H 'content-type: application/json' -d '{
    "shard": "fx-eu-01", "allowRestart": true,
    "symbol": { ... }
  }'
```

That path is data-safe (graceful pod recreation, same PVC, one voter at a time) but it **does**
restart every engine in the shard, so it is not used for zero-impact placement. The GUI disables
non-empty containers-mode targets and labels them `restart required`.

### Graceful shutdown

The shard detail table has a **stop** button per active process. It calls:

```bash
curl -s -X POST http://console.match-eu-1.example/api/v1/symbols/nzdusd/shutdown \
  -H 'content-type: application/json' -d '{}'
```

The manager sets `SymbolDeployment.spec.desiredState=Disabled`,
`SymbolRoute.spec.state=Disabled` and both status phases to `Disabled`. The deployment record,
route, slot/ports and PVC stay; the response returns the operator steps:

- **Supervisor mode:** apply the updated ConfigMap. The supervisor sees the child disappear from
  `processes.json`, sends SIGTERM to that PID, waits up to 30 seconds and keeps the other children
  running. This is the zero-impact shutdown path.
- **Containers mode:** the target is the last active engine in the shard: prune the StatefulSet and
  pods, keep the PVC. If other engines are active, the request returns `409 restart_required`
  because removing a container recreates every pod; pass `{"allowRestart": true}` to accept the
  one-voter-at-a-time roll. The GUI reads the `restart_required` error code, asks for a second
  confirmation, and retries with `allowRestart: true`. The other engines keep quorum while losing
  one voter at a time; their PVCs are untouched. For a zero-impact stop, move the symbol to a
  supervisor-mode shard first. While the operator reports `Progressing`, the GUI shows a rollout
  banner and disables start/stop; a containers-mode row reads `stopping…` or `rolling…` until every
  pod has the new template, rather than implying the container is already gone.

`freeSlots` does not increase and the slot is not reused while the data is retained. Disabled rows
remain visible as `stopped` with a **start** button. Starting is the symmetric operation:

```bash
curl -s -X POST http://console.match-eu-1.example/api/v1/symbols/nzdusd/start \
  -H 'content-type: application/json' -d '{}'
```

The manager reuses the existing deployment, generation, slot, ports and PVC. In supervisor mode
the updated ConfigMap makes the supervisor start that child on all four pods; in containers mode
the workload is re-materialized (or rolled with `allowRestart`) and the same PVC is mounted. The
engine recovers its own WAL/snapshot and rejoins the same four-voter group, so the operator does not
call `/init` or `ConfigureSymbol` again unless the data directory was deleted. The route stays
`Pending` until the engine reports `/ready` and a leader, then it is published back to `Active`.
Use `kubectl -n match-eu-1 exec <pod> -- curl -s http://127.0.0.1:9090/processes` to verify
supervisor children before and after.

### ⬆️ Upgrade a shard image

The shard detail **upgrade** tab has an **Upgrade** button (and the manager exposes the same
action as an API call). It writes the target image and release to the `SymbolShard`; the operator
owns the rollout. The **Target image** control is a picker backed by
`GET /api/v1/images?shard=<name>`: it lists engine images cached on Kubernetes nodes
(`Node.status.images`) and images used by running engine pods, with tags, short digests, node counts
and `● running here` / `◆ configured` markers. Choosing an entry fills the digest-pinned reference;
a reference that is not cached can still be typed into the collapsed **Custom image reference**
field. The separate **preview plan** tab defaults to the live observation (pods, leaders,
config/image, backup timestamp; market-data `/ready` feeds and dynamic symbol counts) and shows
the observation source, warnings and per-process/feed details. Synthetic scenarios live in a
secondary **synthetic simulator** optgroup and are labeled simulated. **Dry-run change diff**
renders the candidate CR/manifest diff and the post-change live plan without writing desired state;
the backend exposes the same as `POST /api/v1/dry-run`. The manager
reads nodes, engine-labeled pods and market-data Deployments read-only (`deploy/rbac.yaml`); if
that listing fails the picker/plan falls back to catalog references or CR status and shows the
warning. The inventory refreshes every 15 seconds,
and the selected target survives the 2-second live catalog refresh. Use a digest-pinned image:

```bash
curl -s -X POST http://console.match-eu-1.example/api/v1/shards/fx-eu-01/upgrade \
  -H 'content-type: application/json' \
  -d '{"image":"matchengine-raft@sha256:<digest>",
       "release":{"wireVersion":7,"snapshotVersion":11,"mixedVersionSafe":false}}'
```

The response reports `changed:false` when the shard already has that image/release. The endpoint
rejects three cases before writing anything:

- `409 release_incompatible` — the current `spec.release` cannot roll to the target under
  `Release::can_roll_to`. Use the stop-the-world procedure in `docs/RUNBOOK.md` instead of forcing
  a mixed-version roll.
- `409 deployment_image_override` — one or more `SymbolDeployment`s in the shard pin their own
  `spec.image`. Update or clear those first so the shard has one image.
- `409 shard_paused` / `422` validation — resume the shard or fix the catalog.

On success the shard moves to `Pending` and `status.rollout` reports progress. The operator applies
the new StatefulSet template, then replaces pods one at a time, transfers a leader only when the
removal is quorum-safe, and waits for every active engine on the replacement pod to be ready. The
GUI shows the rollout bar. If the live pods' release annotations conflict with the target, the
roll stops at `status.releaseBlock`/`ReleaseCompatible=False` with no pods deleted. The capacity
preflight can also stop the apply at `status.capacityBlock`/`CapacityAvailable=False` when the
rendered per-pod or aggregate requests do not fit the nodes.

Keep `mixedVersionSafe: false` unless the new image explicitly supports mixed peers. An image that
crosses wire or snapshot versions is a stop-the-world change: disable routes, stop the shard, then
apply the image/release and start the shard again.

### Dropping a shard

Dropping is only allowed after every engine in the shard is stopped. The **drop shard** button is
disabled while any process is active; the API returns `409 shard_not_idle` and names the symbols
that still need to be shut down. Dropping an idle shard never restarts another engine, and it
detaches the shard's stopped symbols from every `MarketDataService` and `OrderSystem` target list
so no feed or desk keeps a route to a removed engine.

The drop dialog asks the storage question before anything is removed:

- **Keep storage (recommended, default):** prune the StatefulSet/Services/PDB/NetworkPolicy/
  ConfigMap but keep the PVCs. The shard can be recreated later with the same name, replicas and
  storage class; new pods bind the retained PVCs and recover their WAL/snapshot.
- **Delete storage:** also delete the PVCs. The data cannot be recovered from the cluster.

```bash
# Keep the PVCs: the shard can be brought up again.
curl -s -X POST http://console.match-eu-1.example/api/v1/shards/fx-eu-03/drop \
  -H 'content-type: application/json' -d '{"retainStorage": true}'

# Delete the PVCs: destructive.
curl -s -X POST http://console.match-eu-1.example/api/v1/shards/fx-eu-03/drop \
  -H 'content-type: application/json' -d '{"retainStorage": false}'
```

The manager always removes the shard, its deployments, and routes that point at those deployments.
A symbol is removed only if no deployment in another shard still references it, so a migration
shadow survives. The response lists `removedDeployments`, `removedRoutes`, `removedSymbols` and the
predicted `pvcs` (`data-<shard>-0..N-1`), plus the operator steps:

- `prune-workload` (or `remove-catalog` for a reserved shard);
- `keep-storage` or `delete-storage`;
- `verify`.

The manager does not mutate Kubernetes for a drop. The GUI requires typing the shard name and defaults to
keeping storage. Dropping a shard does not delete its backups; only the PVC deletion is
irreversible.

### Live plan, dry-run and secondary simulation scenarios

`GET /api/v1/shards/{name}/plan` and `GET /api/v1/market-data-services/{name}/plan` default to a
live observation. In CRD mode the manager reads pods/Deployments read-only, probes engine
`/health`+`/metrics`+`/pretrade/status` and market-data `/ready`+`/metrics`+`/discovery/status`,
uses the CR status as a per-row fallback, and reads the shard's backup timestamp from
`match-backup-status`; the response labels `observationSource: "live"` and
`observationOrigin: "kubernetes"` with any degraded-probe warnings. Offline memory/JSON stores
label the status-derived observation `observationSource: "live"` /
`observationOrigin: "catalog-status"`. Market-data plans use the observed dynamic discovery
symbols (not only static feed groups) for counts, readiness and the feed gate.

`POST /api/v1/dry-run` validates a candidate change against
a catalog clone, renders the affected manifests, returns field-level `catalogDiff`/`manifestDiff`
plus `beforeSpec`/`afterSpec`/`rendered`/`capacity`, and for shards/market-data includes the
post-change live `livePlan`. It never writes CRDs, applies workloads or appends audit rows. The
GUI shows these diffs in the plan tabs.

The secondary simulator scenarios are `fresh`, `ready`, `degraded`, `leader-loss`, `config-drift`
and `upgrade` for shards, and `fresh`, `ready`, `healthy`, `behind`, `degraded` and `paused` for
market-data services. They are synthesized from the catalog (except that discovery-enabled
market-data scenarios reuse the observed symbol set from status), never read from a cluster, and
are explicitly labeled `simulated` in the API and GUI. The synthesized image for every scenario
except `upgrade` is the shard's `spec.image`; `upgrade` uses the older demo image so the
rolling-restart path can be exercised.

## 🧱 What the renderer emits

For one shard:

- a `ConfigMap` with the derived slot/port map (a cache, not the source of truth);
- engine pods receive `MATCHENGINE_HTTP_WRITES=0` when `spec.httpWrites` is `false` (the default is
  `true`), making the gRPC application API the only order-mutation path while keeping
  `ConfigureSymbol` available for the operator;
- a headless `Service` with one HTTP and one Raft port per process, `publishNotReadyAddresses:
  true` (bootstrap needs DNS before readiness);
- a metrics `Service`;
- a leader `Service` for dedicated shards (packed shards use `SymbolRoute.status.leaderAddr`);
- a `PodDisruptionBudget` with `minAvailable: replicas - 1`;
- a `NetworkPolicy` allowing Raft and console peer HTTP only between shard pods, HTTP from
  gateway/observability/control-plane namespaces, supervisor `/processes` (`9090`) from the
  control-plane namespace, ledger worker gRPC on the Raft range, plus DNS and HTTPS egress;
- a `StatefulSet` with `podManagementPolicy: Parallel`, `updateStrategy: OnDelete`, one engine
  container per deployment, per-container probes on `/health` and `/ready`, a shared `data` PVC
  and a `tmp` `emptyDir`.

An empty reserved shard (containers or supervisor) renders only the `ConfigMap`,
`PodDisruptionBudget` and `NetworkPolicy`; no Services, StatefulSet, pods or PVCs are materialized
until the first symbol is bound. Binding the first symbol adds the Services, leader Service
(dedicated) and StatefulSet. A shard whose deployments are all `Disabled` renders the same minimal
set: the workload is pruned while the PVCs are retained, and starting a symbol recreates the
StatefulSet from those PVCs. A reserved supervisor shard therefore consumes no idle pods or PVCs
and drops with `mode: reserved`, no `pvcs` and no storage-retention step.

For **supervisor** mode the StatefulSet has one `supervisor` container and a read-only ConfigMap
volume; `processes.json` lists the child processes. The headless and metrics Services expose the
full reserved port range, and the supervisor container declares those ports. Adding a
`SymbolDeployment` changes only the ConfigMap, so the pod template and existing child processes
stay untouched. Disabled deployments are omitted from `processes.json`, which stops exactly that
child.

Containers bind their stable pod DNS name (`$(POD_NAME).<shard>-headless.<namespace>.svc...`)
on their own HTTP port. The engine's `--id` is the pod ordinal, which repeats across processes;
the port selects the Raft instance. The image is expected to run as a non-root user (see the
design doc, §5.4).

`--profile local` relaxes required pod anti-affinity to preferred, drops the zone spread
constraint and defaults the storage class to `local-path`, for OrbStack/k3d.

## 🔗 Engine console links

The shard detail page links every engine process through the manager's reverse proxy:

```
/api/v1/shards/<shard>/processes/<symbol>/pods/<pod>/console/
```

The browser only needs the manager origin. The proxy dials the pod's
`<shard>-<pod>.<shard>-headless.<namespace>.svc.cluster.local:<httpPort>/console/`, follows the
leader reported in CR status (`SymbolShard.status.symbols`, `SymbolDeployment.status` and
`SymbolRoute.status`, falling back to pod 0 only when no leader is known), and rewrites the
console's absolute asset/API paths onto the proxy prefix. The shard overview reads the same live
status (`observationSource: "live"`); synthetic scenarios are opt-in via `?scenario=…` and are
clearly labeled as simulated. Only the console assets, `/console/api/*`, the five guarded
console actions, `/health` and `/events` are forwardable; `/init`, `/write`, `/read` and Raft RPCs
are not. The manager therefore needs network access to engine pods, which it has in-cluster.

When the manager runs outside the cluster, set a dial host instead of the pod FQDN:

```bash
cargo run -- serve --engine-console-host 127.0.0.1
```

The ports still come from each deployment's placement, so this works when local engines listen on
the catalog's HTTP ports. The direct pod URL remains in the shard detail payload as
`engineConsoles[].url` for `kubectl port-forward` use; the GUI uses `proxyUrl`.

The ledger console proxies (`/api/v1/ledger-services/{name}/console/*`,
`/api/v1/perp-ledger-services/{name}/console/*` and
`/api/v1/option-ledger-services/{name}/console/*`) rewrite double-quoted, single-quoted and
template-literal console URLs, including `/console/…`, `/health`, `/events` and console-relative
`api/…` fetch paths, onto the manager proxy prefix. Spot order search and perp/options lookup
therefore work through the manager origin without hitting `/console/api/…` on the manager itself.
`ConsoleOptions` also exposes `ledger_host`/`ledger_port` overrides for local demos and proxy tests.

## 🌐 Local ingress for demo hosts

The renderer emits class-less `Ingress` objects for the order-system base host and its per-shard
aliases, plus market-data services; `deploy/web-ingress.yaml` adds the control-plane console
(`console.match-eu-1.example`) and the engine-console origin (`engine.match-eu-1.example`). On
OrbStack nothing serves them by default: there is no cloud
LoadBalancer, NodePorts are not reachable from macOS, and binding port 80 needs root. Install the
bundled controller and publish it through the Docker front door:

```bash
kubectl apply -f deploy/ingress-nginx.yaml
kubectl -n ingress-nginx rollout status deploy/ingress-nginx-controller --timeout=180s
kubectl apply -f deploy/web-ingress.yaml
../scripts/ingress-frontdoor.sh start
```

Then open `http://console.match-eu-1.example/` for the control plane,
`http://engine.match-eu-1.example/` for the engine-console index, or
`http://orders.match-eu-1.example/api/v1/` for the single stateless order BFF. The former
`users-<n>.orders.match-eu-1.example` hosts remain as migration aliases to the same Service.

`deploy/ingress-nginx.yaml` is a single-controller ingress-nginx install that watches Ingresses
without a class, so the existing objects need no annotation. `scripts/ingress-frontdoor.sh` labels
the `ingress-nginx` namespace `matching.io/role=gateway` (the rendered market-data and engine
NetworkPolicies admit that role), writes an `nginx:alpine` proxy config that keeps the `Host`
header and WebSocket upgrades, and publishes it on `127.0.0.1:80`. The controller Service stays
`ClusterIP`; re-run `start` if that Service is recreated. Use `status` and `stop` for lifecycle
checks, or pass another host port (`start 8080`) when 80 is taken. The front door is HTTP-only; keep
a market-data service's `websocket.tlsSecret` empty in the demo so the controller does not redirect
the `web ui` link to an unpublished 443.

The minimal quickstart uses the same controller with its own three-listener Docker front door
(`match-quickstart-frontdoor`) on `127.0.0.1:8080` (terminal), `:8099` (control plane) and
`:18081` (order BFF), managed by `scripts/quickstart-orbstack.sh` from
`deploy/quickstart/ingress.yaml`. The quickstart front door rewrites `Host` and `Origin` per
listener so same-origin browser mutations pass the manager and order-system guards; see
[`docs/RUNBOOK.md`](../docs/RUNBOOK.md#reach-the-demo-ingress-hosts).

This path is for the local demo only. It terminates no TLS, performs no authentication or rate
limiting, and is not a substitute for the production gateway.

## 🧠 What the planner decides

`reconcile::plan_shard` returns a plan, not a mutation. The order is:

1. **Wait for pods** — no `/init` until every pod for that process is healthy.
2. **Bootstrap** — one `POST /init` per process with the four voter FQDNs. A process that
   already reports voters is never re-initialized.
3. **Membership** — a voter-set mismatch becomes `POST /change-membership`, never a
   StatefulSet replica edit.
4. **Symbol config** — apply `ConfigureSymbol` through the leader when the observed hash
   differs, then verify `/read symbol_config`.
5. **Routing** — publish the observed leader into `SymbolDeployment`/`SymbolRoute` status.
6. **Upgrade** — `auto` picks:
   - rolling when the target release keeps wire v7 / snapshot v11 (or declares
     `mixedVersionSafe`): transfer leadership off each pod, restart it, wait for `/ready`;
   - stop-the-world otherwise: require a verified backup newer than 24 h, pause routes,
     snapshot every process, restart all pods together.

A paused shard produces no mutation steps. A stop-the-world upgrade without a fresh backup is
blocked and returns the backup step first.

## ✅ Validation rules

`validate.rs` encodes the constraints that are expensive to discover at runtime:

- DNS-1123 names, one symbol per process, unique slot and HTTP port per shard;
- `httpPort == httpBasePort + slot` and `raftPort == httpPort + 1000`;
- at least 3 voters; unset WAL fsync requires 4 voters; `raft.asyncWal` requires
  `walFsync.mode: every`; `raft.coreWorkers` is bounded to 16;
- dedicated shards use exactly one process per pod; packed shards default to 20 (lab full-chain
  profile 100, validator ceiling 128);
- `priceTick` precision ≤ `priceDecimals`, `baseLot` precision ≤ base decimals;
- ETF/equity bases force `feeAssetPolicy: quote`;
- CPU/memory requests are non-zero and do not exceed limits;
- nodes, deployments and routes must resolve to each other, and symbol IDs are unique per cell;
- images should be digest-pinned (warning);
- supervisor shards with multiple children should size `defaultProcessResources` for the aggregate
  and set `packing.resourcesSizedForAggregate: true` after reviewing the container limits (warning
  otherwise).

Errors block rendering; warnings do not.

## 🧪 Tests and CI

```bash
cargo fmt --manifest-path k8s_control_plane/Cargo.toml -- --check
cargo clippy --manifest-path k8s_control_plane/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path k8s_control_plane/Cargo.toml --locked
```

The suite covers the CRD model, validation rules, renderer output (including the stable supervisor
pod template, disabled-process filtering and the read-only console Service/Ingress), the canonical
internal-symbol → display-label mapping (`symbolLabels`), JSON persistence, the CRD manifests/status
subresources, catalog ↔ CRD backup/restore and spec/status diffing, the operator's Lease expiry,
status/route computation, leader-label selection and workload rendering, every API endpoint
(including the containers restart guard, the supervisor zero-impact shutdown, the retained-data
start and the idle-shard drop with both storage choices), and each planner path (fresh bootstrap,
blocked bootstrap, membership drift, config drift, leader loss, rolling upgrade, stop-the-world
backup gate, paused shard, disabled processes). The operator is also exercised against OrbStack:
Lease acquisition/handover, apply/prune of a reserved and a dedicated shard, PVC retention, status
conditions and leader-label removal. A separate OrbStack run proves the full operator lifecycle on
a packed containers shard: four-voter `/init`, `ConfigureSymbol`, leader label/Service, adding a
second symbol, stopping it, re-adding it, image and config rolls, with the per-pod quorum gate and
leader handoff. The root crate adds `tests/cluster/test_supervisor.rs` (add/remove PID stability,
restart backoff, max-child backpressure, orphan cleanup) and `tests/cluster/test_shutdown.rs`
(prompt SIGTERM shutdown of the real engine process).

`scripts/operator-acceptance.sh` is the repeatable live acceptance matrix for the whole control
plane. `render` re-checks the containers, supervisor and reserved templates against existing
shards without mutating anything, and asserts the order-system render (one stateless Deployment and
HPA, base-host plus per-shard alias Ingresses, a one-replica HPA floor with a 70% CPU target,
`maxUnavailable: 0` with one surge pod, and no Deployment `spec.replicas`); `run` creates private
`acc-*` shards and exercises containers
readiness/write, explicit leadership transfer, digest-pinned image roll and rollback (one-at-a-time
pod replacements, quorum-safe readiness and manager 0/33/66/100 percentages), stop/start PVC and
book continuity, supervisor zero-impact add/stop/start with child PID continuity, reserved
supervisor create/drop with no StatefulSet/pods/PVCs or retention step, migration with a
non-overlapping `raftIdOffset` and rollback, and brownfield adoption
without recreating the StatefulSet, PVCs or pods. `cleanup` removes every acceptance CR, workload
and retained PVC. The rollout candidate is the pure `decide_shard_rollout`; unit tests pin the
terminating-pod, replacement-ready, non-running/non-leader/leader order, unsafe-pod skip and release
block invariants.

The full nine-phase matrix passes in ~705s on the OrbStack runner. Cleanup
prunes the acceptance feed groups the manager adds to every market-data service, and the NATS probe
uses a Service port-forward so a market-data image does not need `curl` in its runtime. A nightly
`.github/workflows/operator-acceptance.yml` job runs `render` plus the full matrix on a self-hosted
OrbStack runner.

The crate is standalone (`[workspace]` in its `Cargo.toml`) but has a dedicated
`k8s-control-plane` job in `.github/workflows/ci.yml` that runs fmt, Clippy and
`cargo test --locked`. The `msrv` job also runs `cargo check --all-targets --locked` against this
crate on Rust 1.95.

## ⚠️ Deliberate limitations

- The reference operator applies/prunes workloads, labels the dedicated-shard leader, writes
  status, bootstraps/configures Raft groups (`/init`, learners, membership, `ConfigureSymbol`),
  runs quorum-safe containers-mode add/start/stop rolls, executes PVC retention and performs
  cross-shard cutover/rollback with `raftIdOffset`.
- No admission webhooks, finalizers or multi-version CRD conversion. The CRD schema uses
  preserve-unknown fields; typed schemas are a follow-up.
- Supervisor mode is a reference pod agent (`src/bin/match_supervisor.rs`); it
  manages children under the shared container CPU/memory limit with bounded restart backoff,
  max-child backpressure, orphan cleanup, opt-in per-child cgroup v2 placement and optional
  rotating per-child logs. Cgroup writes are fail-open when the pod cannot delegate a writable
  subtree; validate that on a Linux node with delegation before relying on per-process limits.
- Status is synthesized for the demo; there is no per-process status endpoint in the engine yet
  (phase 2 in the design doc). CRD status writes are rate-limited coalescing writes, not a full
  operator status controller.
- Engine PVC backup/restore lives in the `backup`/`restore` CLI, and `deploy/backup.yaml`
  adds the scheduled upload, retention, signed drill and freshness checks. The local demo has no
  CSI `VolumeSnapshot`/`VolumeGroupSnapshot` CRDs or snapshot driver, so only the checksummed
  CRD/etcd bundle path is live-validated. Validate the volume path on a snapshot-capable cluster.
  CRD backup/restore and the scheduled CRD drill are tested.
- The spot, perpetual, delivery-futures and options ledgers are rendered as `LedgerService`/`PerpLedgerService`/`DeliveryLedgerService`/`OptionLedgerService` (voters, Services, PDB, NetworkPolicy and workers). #38a PostgreSQL schema/migrations and the projector batch/checkpoint are complete (2026-12-31; the quickstart deploys a lab PostgreSQL and one projector per spot/perp shard, now using bounded `--commit-max-*` batch lanes plus the 2027-01-02 zero-timestamp backfill/fallback migrations); journal rebuild, projector lag metrics, reconciliation and DB-failover drills (#38b–#38e/#39c), user-range routing (#43e/#46g deferred) and the delivery dry-run target kind remain open.
- Manager requests carry `X-Request-ID` end to end: accepted or generated at the edge, echoed on every response (including errors), logged with method/path/status/latency, stored on audit rows and error bodies, forwarded to the engine/ledger console proxies, and shown in the GUI audit/error text. Audit rows outside a request use `system`.
- Audit rows record `actor`, `source` (`manager`/`console`/`system`), `requestId`, `action`,
  `target`, `detail`, `reason`, `operationId`, `approvalId`, `atMs`, and the before/after entity
  snapshots plus a field-level `diff` (for proxied console mutations, the request/response payload
  and status). Attribution comes from trusted gateway/operator headers:
  `X-Actor`/`X-Forwarded-User`/`X-Auth-Request-User`, `X-Audit-Reason`/`X-Operator-Reason`/`X-Reason`,
  `X-Operation-ID` and `X-Approval-ID`; absent values fall back to `api`/`demo` and empty IDs.
- Every mutating manager endpoint and every non-GET engine/ledger console proxy action records an
  audit row, including no-op requests (marked `unchanged`). `Store::mutate` also attaches the
  catalog diff to rows and adds a fallback row if a future mutation forgets to name itself.
  Preview/plan GET/POST and `POST /api/v1/dry-run` requests are read-only and not audited.
  Rejected/unauthorised requests still return the normal error envelope.
- `--audit-log <path>` (or `CONTROL_PLANE_AUDIT_LOG`) enables the append-only JSONL log. The
  manager appends each new row under the mutation lock and `fsync`s before acknowledging the
  mutation; startup replays complete rows (truncating only a torn trailing line and refusing a
  malformed mid-file row), merges them with any JSON-catalog history, and continues the ID
  sequence. The bundled `deploy/manager.yaml` and quickstart manager Deployments mount a `1Gi`
  PVC at `/data` and pass `/data/audit.jsonl`. Without the flag (tests/CLI demos) audit stays in
  memory only. The log is single-writer: keep one manager replica or serialize managers externally
  until #61n adds leader/lease locking; rotation/archival is left to PVC snapshots or an external
  shipper.
- Destructive or active-changing GUI actions share one guarded-action modal instead of native
  `prompt`/`confirm` dialogs: it shows the target, action, impact and current→target diff,
  requires typing the resource name, accepts an optional change reason and approval ID (sent as
  `X-Audit-Reason`/`X-Approval-ID`), and provides action-specific inputs (image picker/custom
  reference, option-ledger release, voter count, rolling-restart acknowledgement). Order-system
  pause/start, symbol stop/start, shard upgrade/simulate, market-data/shard/ledger/terminal
  rollbacks, spot/perp/options upgrades and option-ledger scale/pause/resume/delete all use it.
  The server still enforces its own guards (option-ledger pause/dependency/backup checks,
  CRD-mode simulate refusal, `restart_required`, compatibility checks) so API callers cannot
  bypass the UI.
- No authentication or authorization yet (#61a). Actor/reason/approval headers are trusted
  gateway/operator attribution, not verified identity: anyone who can reach the manager directly
  can spoof them, so expose the manager only on an operator-only network until OIDC/RBAC/TLS lands.
  There is no multi-user concurrency control beyond the write mutex and Kubernetes
  `resourceVersion` checks.

The engine interface used by the plans is real: `/init`, `/add-learner`,
`/change-membership`, `/write {"ConfigureSymbol": …}`, `/read symbol_config`, `/ready`,
`/metrics`, and the console actions for transfer-leader and snapshot.
