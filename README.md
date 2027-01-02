```
███╗   ███╗ █████╗ ████████╗ ██████╗██╗  ██╗███████╗███╗   ██╗ ██████╗ ██╗███╗   ██╗███████╗    ██████╗  █████╗ ███████╗████████╗
████╗ ████║██╔══██╗╚══██╔══╝██╔════╝██║  ██║██╔════╝████╗  ██║██╔════╝ ██║████╗  ██║██╔════╝    ██╔══██╗██╔══██╗██╔════╝╚══██╔══╝
██╔████╔██║███████║   ██║   ██║     ███████║█████╗  ██╔██╗ ██║██║  ███╗██║██╔██╗ ██║█████╗      ██████╔╝███████║█████╗     ██║
██║╚██╔╝██║██╔══██║   ██║   ██║     ██╔══██║██╔══╝  ██║╚██╗██║██║   ██║██║██║╚██╗██║██╔══╝      ██╔══██╗██╔══██║██╔══╝     ██║
██║ ╚═╝ ██║██║  ██║   ██║   ╚██████╗██║  ██║███████╗██║ ╚████║╚██████╔╝██║██║ ╚████║███████╗    ██║  ██║██║  ██║██║        ██║
╚═╝     ╚═╝╚═╝  ╚═╝   ╚═╝    ╚═════╝╚═╝  ╚═╝╚══════╝╚═╝  ╚═══╝ ╚═════╝ ╚═╝╚═╝  ╚═══╝╚══════╝    ╚═╝  ╚═╝╚═╝  ╚═╝╚═╝        ╚═╝
```

# ⚡ Matchengine Raft

<p align="center">
  <img src="./match_engine/MatchEngineRaft.png" alt="Matchengine Raft logo" width="380">
</p>

[![CI](https://github.com/raymondshe/matchengine-raft/actions/workflows/ci.yml/badge.svg)](https://github.com/raymondshe/matchengine-raft/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/rust-%E2%89%A5%201.95-orange.svg)](https://www.rust-lang.org)
[![Cloud native](https://img.shields.io/badge/cloud--native-Kubernetes%20%2B%20CRDs-blue.svg)](#cloud-native-by-design)
[![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](./LICENSE)
[![Snapshot v11](https://img.shields.io/badge/snapshot-v11-blue.svg)](./docs)
[![Market-data wire v7](https://img.shields.io/badge/marketdata%20wire-v7-blue.svg)](./docs/MARKET_DATA_PLAN.md)
[![Spot ledger wire v10](https://img.shields.io/badge/spot%20ledger%20wire-v10-blue.svg)](./ledger/README.md)
[![Perp wire/snapshot v8](https://img.shields.io/badge/perp%20wire%2Fsnapshot-v8-blue.svg)](./perp_ledger/README.md)
[![Options wire/snapshot v3](https://img.shields.io/badge/options%20wire%2Fsnapshot-v3-blue.svg)](./options_ledger/README.md)
[![Delivery wire/snapshot v1](https://img.shields.io/badge/delivery%20wire%2Fsnapshot-v1-blue.svg)](./delivery_ledger/README.md)
[![WAL fsync: configurable](https://img.shields.io/badge/WAL%20fsync-configurable-blue.svg)](./docs/STORAGE.md)

**A deterministic, Raft-replicated matching and clearing core for research, education and
licensed-institution technology evaluation.**

<sub>[中文 README](./README_CN.md)</sub>

Matchengine Raft is a **general-purpose matching, ledger and clearing infrastructure project**
written in Rust. It provides a deterministic price-time matching engine, replicated ledgers and
clearing workflows, market-data transport and Kubernetes-native operations for technical
experimentation. It is **not a turnkey exchange, brokerage, clearing agency, custodian, payment
service, or virtual-currency trading solution**.

<span style="color: purple;">This is an open source project to demonstrate how exchange software can be created and maintained by a one-person company.</span>

> **Grid trading — in design and implementation.** The platform is actively designing and
> implementing a Grid trading service: product-ledger-native strategy sub-accounts, the pure
> deterministic `grid-core` state machine, BFF `/api/v1/grids` routes and a Spot Grid terminal
> workspace. The ledger/BFF/terminal MVP is live on existing spot targets (GBP/USD, SPYI/USD and XAU/USD);
> fill-driven replenishment, replicated admission controls, the stateless grid observer, the
> dedicated `GRID_*` private stream and the terminal parity workspace (#69g) are live; control-plane
> rollout/limits (#69e) and public grid API assurance (#69f) remain in progress.
> See the [Grid trading functional spec](./docs/grid/GRID_TRADING_FUNCTIONAL_SPEC.md) and the
> [implementation plan](./docs/grid/GRID_TRADING_IMPLEMENTATION_PLAN.md).

**This page:** ☁️ [Cloud-native](#cloud-native-by-design) · 🚚 [Delivery futures](#delivery-futures) ·
📈 [Options](#options-service) · ♾️ [Perpetual](#perpetual-service) · 💱 [Spot](#spot-service) ·
🧮 [Grid trading — design + implementation in progress](#grid-trading-service) ·
🧱 [Shared platform](#shared-foundation-for-all-services) · 🏗️ [Architecture](#architecture) ·
🚀 [Quick start](#quick-start) · 📊 [Performance](#performance) ·
📚 [Documentation](#documentation-and-testing) · ⚖️ [Scope and compliance](#scope-and-compliance).

## ✨ Why Matchengine Raft

- **One core, five product services.** A deterministic price-time engine powers spot, perpetual,
  options and delivery-futures markets plus the Grid trading service built on the spot ledger.
  Product-specific ledgers and risk models stay isolated behind replicated outbox pipelines, so
  one market's traffic or snapshots never touch another's balances.
- **Cloud-native by design.** Kubernetes is the control plane, not an afterthought: the
  `matching.io/v1` CRDs hold desired state in the API server, a Lease-elected operator reconciles
  workloads with quorum/release/capacity gates, and stateless BFF, terminal, market-data and worker
  replicas scale independently of the replicated Raft voters.
- **Exact at exchange scale.** Every price, quantity, fee and PnL uses 18-decimal fixed point from
  API input through matching, events and snapshots—no `f64` in the matching path.
- **Ledger-first, crash-safe order flow.** The BFF commits a durable reservation and returns `202`;
  a replicated lease elects the sole dispatcher that writes to the engine, and the ingestor applies
  fills in deterministic log order. Replay, snapshots and backup/restore preserve that history.
- **A real trader front end.** The shared React/TS terminal includes Spot, Perpetual, Delivery,
  Options, Grid and Wallet pages: live WebSocket books and tape, charts, order tickets, positions
  and risk, TP/SL, collateral transfers, dollar-denominated delivery contract selection, a
  chain-first options workspace, a Spot Grid workspace and a responsive mobile layout.
- **A complete local lab in one script.** The OrbStack quickstart deploys spot, perpetual,
  delivery futures and a live multi-expiry QQQ/USD options chain together with market data, the
  terminal, history storage and the Kubernetes control plane.
- **Observable by construction.** Inspect logs, dump snapshots, reproduce fills, watch the book in
  embedded consoles, scrape `/metrics`, and monitor the platform with the provided Grafana and
  alerting stack.

<a name="cloud-native-by-design"></a>
## ☁️ Cloud-native by design

Matchengine Raft is built as a Kubernetes-native platform, not a set of processes wrapped in a
container. The control plane, lifecycle and operations are declarative and cloud-native:

- **Desired state in the Kubernetes API server.** The `matching.io/v1` CRDs describe engines,
  ledgers, options catalogs, delivery cells, market data, order systems and terminals. A Lease-elected
  operator renders workloads, PDBs, NetworkPolicies, ConfigMaps and Ingresses, bootstraps Raft,
  applies symbol configuration and writes only the `LiveContract` read-model changes that actually
  moved. Nothing writes to etcd directly.
- **Safe, gated rolling operations.** The operator rolls one pod at a time behind readiness,
  quorum, release and capacity gates, retains expired PVCs for a bounded window, and supports
  cross-shard cutover/rollback. Per-target Lease/HPA controls, PDBs, graceful drain, signed
  backup/drill bundles and service state digests are part of the platform contract.
- **Stateless edges, replicated state.** The order BFF, trading terminal, market-data service and
  worker supervisors are stateless or leader-elected replicas that scale horizontally; the
  matching engines and spot/perp/options/delivery ledgers keep the replicated state in Raft voters
  with segmented WALs and atomic snapshots. Workers discover leadership through replicated leases
  instead of pod-local locks.
- **One shape from laptop to production.** The OrbStack quickstart runs the same CRDs, operator,
  ingress front door, market-data history store, BFF and terminal on loopback ports 8080/8099/18081
  with no port-forward shell; kustomize overlays and digest-pinned images carry the same topology
  into production clusters. Metrics, `/health`/`/ready` probes, embedded ledger consoles, Grafana
  dashboards and structured logs make the platform observable by default.

<a name="three-services-one-platform"></a><a name="five-product-services-one-platform"></a>
## 🌐 Five product services, one platform

| | 🚚 **Delivery futures service** | 📈 **Options service** | ♾️ **Perpetual service** | 💱 **Spot service** | 🧮 **Grid trading service** *(design + implementation)* |
|---|---|---|---|---|---|
| **Product** | Dated, cash-settled inverse (coin-margined) quarterly futures, current + next quarter for BTC/ETH | European, cash-settled single-leg options on a liquid ETF/fiat underlying (QQQ/USD reference) | USDT-margined linear perpetuals with isolated margin and mark-price risk | Spot trading with pre-trade holds, maker/taker fees and asset-aware settlement | Spot grid strategies on existing spot targets (GBP/USD, SPYI/USD, XAU/USD): arithmetic price ladder, isolated strategy sub-account, TP/SL, live add/take funds. **Status: ledger/BFF/terminal MVP plus fill-driven replenishment, admission controls, grid observer, dedicated `GRID_*` private stream, revisioned TP/SL editing and terminal parity live; control-plane rollout and public grid API assurance remain** |
| **Ledger** | [`delivery_ledger/`](./delivery_ledger/README.md) — separate OpenRaft group, wire **v1**, snapshot **v1** (`MRDLVSNAP`) | [`options_ledger/`](./options_ledger/README.md) — separate OpenRaft group, wire **v3**, snapshot **v5** | [`perp_ledger/`](./perp_ledger/README.md) — separate OpenRaft group, wire **v8**, snapshot **v9** | [`ledger/`](./ledger/README.md) — separate OpenRaft group, wire **v10**, snapshot **v14** | [`grid-core/`](./grid-core/README.md) pure state machine + [`ledger/`](./ledger/README.md) strategy sub-accounts, fill-driven grid lifecycle and admission controls (wire **v10**, snapshot **v14**) |
| **Order path** | `PlaceDeliveryIntent` → `delivery-dispatcher` → engine → `delivery-ingestor` → inverse position | `PlaceOptionIntent` → dispatcher → engine → ingestor → position | `PlacePerpIntent` → `perp-dispatcher` → engine → `perp-ingestor`/D21 router → position | `PlaceIntent` → dispatcher → engine → ingestor → holds/fees | `CreateGrid`/`FenceGrid`/`TransferStrategyFund` → strategy sub-account + child intents in the spot ledger → dispatcher → engine (post-only ladder); atomic fill settlement + replenishment + traffic-class dispatch |
| **Risk model** | Isolated base-coin margin, no funding, mark-price liquidation/ADL, close-only cutoff, expiry window settlement and insurance/shortfall | Stress IM/MM, 5×/8× writer caps, close-only and forced liquidation | Isolated margin, leverage tiers, mark, funding, liquidation/ADL/insurance | Pre-trade holds, exact fee deduction, no position risk | Isolated strategy account, base/quote funding envelope, deterministic `required_reserve`/`takeable`, target tick/lot rules, replicated policy and kill switch |
| **Highlights** | Current+next quarter with date-qualified selector, 30-minute index-average settlement, spot↔delivery base-coin bridge, worker supervisor, `DeliveryLedgerService` cell | Chain-first terminal, windowed 500-strike chain, daily expiry rotation, Compatible API | Mark-triggered TP/SL, multi-venue mark, engine-order ADL + backstop auction, spot↔perp collateral bridge | Coalesced `Submit` batching, `SubmitBatch`, claim/lease outbox, exact 18-decimal accounting | Deterministic `grid-core`, `AccountOwner::Strategy` sub-accounts, `/api/v1/grids` routes, Spot Grid terminal (`?view=grid`), live GBP/USD + SPYI/USD + XAU/USD targets; see the [implementation plan](./docs/grid/GRID_TRADING_IMPLEMENTATION_PLAN.md) |
| **Try it** | `./scripts/quickstart-orbstack.sh` → `/?view=delivery` | `./scripts/quickstart-orbstack.sh` | `./scripts/demo-perp-mvp.sh` | `./scripts/demo-local-mvp.sh --terminal` | `/?view=grid` on the OrbStack lab · `./scripts/demo-spot-grid.sh` |

**Liquidity:** [liquidity-rs](https://github.com/raymondshe/liquidity-rs) is the liquidity solution
for the exchange, covering the spot, perpetual, options and delivery-futures markets.

<a name="delivery-futures"></a><a name="delivery-futures-next-priority"></a>
## 🚚 Delivery futures — inverse COIN-M quarterly contracts

Delivery futures V1 is **implemented end to end** in the OrbStack lab: dated, cash-settled,
inverse (coin-margined) quarterly contracts modelled on the COIN-M convention, running BTC/USD and
ETH/USD current + next quarter contracts (`BTCUSD_QUARTER`, `BTCUSD_NEXT_QUARTER`,
`ETHUSD_QUARTER`, `ETHUSD_NEXT_QUARTER`) with expiry dates. Collateral, fees, margin and PnL are in
the base coin; there is no funding, expiry is the last Friday of Mar/Jun/Sep/Dec at 08:00 UTC,
close-only starts 10 minutes before expiry, and settlement uses the arithmetic mean of one-second
index samples over the last 30 minutes (1,800 samples).

<a href="./docs/delivery-futures.html"><img src="./docs/delivery-futures.png" alt="Delivery futures V1 architecture: BFF/API/terminal, per-coin delivery ledger cells, worker supervisor hosting dispatcher, ingestor, bridge, mark, expiry and liquidator children, spot escrow bridge, packed supervisor engine shards, market data and the Lease-elected operator managing DeliveryLedgerService" width="1000"></a>

<p align="center"><em>Delivery futures V1: one inverse delivery ledger cell per collateral coin, one
supervisor-managed worker set per cell, a packed supervisor engine shard, the shared spot escrow
bridge and the Lease-elected control plane. 🖼️ <a href="./docs/delivery-futures.html">Open the
interactive diagram</a>.</em></p>

- **[`delivery_ledger/`](./delivery_ledger/README.md)** — separate OpenRaft group, wire **v1** /
  snapshot **v1** (`MRDLVSNAP`): inverse contract-multiplier math, tiered base-coin IM/MM, harmonic
  entry price, base-coin fees/PnL, `Listed → Trading → CloseOnly → ExpiryHalt → Settling →
  Settled → Delisted` lifecycle, paged idempotent settlement with insurance/shortfall and no
  negative balances, D21 router postings and the `delivery-ledger` / `delivery-cli` / worker
  binaries. `delivery-dispatcher` is the sole engine writer; `delivery-ingestor` applies ordered
  fills; `delivery-bridge` moves base coin between the spot escrow and delivery account;
  `delivery-expiry` drives cutoff/halt/settlement; `delivery-liquidator` proposes inverse
  mark-price liquidations and stops at `ExpiryHalt`; `delivery-mark` publishes index/mark and the
  rolling settlement window (V1 mark equals the spot index in `--live` mode, with
  `mockIndex` only for offline mode and live fetch failures published unhealthy/not checkpointed;
  basis fields stay zero).
- **Control plane** — the manager/operator owns `DeliveryLedgerService` cells: it validates
  contracts and spot routes, renders the Raft StatefulSet, API/headless/mark Services, bootstrap
  and worker ConfigMaps, PDB, NetworkPolicy and one worker-supervisor Deployment per cell, and
  writes cell status/conditions. `OrderSystem` delivery targets carry the ledger/mark addresses and
  contract terms.
- **BFF and terminal** — `order_system/` exposes `Product::Delivery`, base-coin holds and inverse
  margin/fee estimates, contract-status and mark-health/price-band gates, shared order/conditional/
  wallet routes, and native `/delivery/v1/{contracts,mark/{symbol},positions,account,orders,settlements}`
  reads. Reduce-only delivery orders post no initial margin and hold only the base-coin fee reserve
  across placement, conditionals and amend; live marks that are mock-only or jump beyond
  `maxMarkDeviationBps` are rejected by the BFF and ledger. The terminal's **Delivery** page (`/?view=delivery`) shows date-qualified contract
  choices, a contract strip with phase/expiry countdown/multiplier/mark, an integer-contract
  inverse ticket, positions/orders and a Delivery wallet account with spot↔delivery transfers.
- **Quickstart lab** — `match-quickstart` runs `delivery-btc` and `delivery-eth` (contracts 1/2,
  symbols 101–104, API ports 7500/7510, mark ports 7505/7515) behind one packed
  `quick-delivery` supervisor engine shard (slots on 21301–21304) and per-cell worker supervisors.

![Live BTC/USD and ETH/USD delivery futures terminal](./docs/delivery/trading-terminal-delivery.png)

*Live BTC/USD and ETH/USD delivery futures terminal on the OrbStack quickstart: date-qualified contract selector, contract strip with phase/expiry/mark, inverse contract ticket, positions/orders and the Delivery wallet bridge.*

The V1 architecture, decisions D1–D16, remaining work and detailed status are in
[`docs/delivery/README.md`](./docs/delivery/README.md); the design record is in
[`DELIVERY_FUTURES_DESIGN.md`](./docs/delivery/DELIVERY_FUTURES_DESIGN.md), product mechanics in
[`DELIVERY_FUTURES_SURVEY.md`](./docs/delivery/DELIVERY_FUTURES_SURVEY.md), and the source-code
reuse map in [`DELIVERY_FUTURES_REUSE_MAP.md`](./docs/delivery/DELIVERY_FUTURES_REUSE_MAP.md).
The quarterly listing/rollover planner is opt-in (`spec.listing`); `/dapi/v1` compatibility,
SMA-basis/multi-venue index refinement and scale/failure-drill hardening remain planned.

<a name="options-service"></a>
## 📈 Options — ledger, pricing, control plane and terminal

Options V1 runs alongside the perpetual service with its own OpenRaft ledger and release train.
It supports European, cash-settled, single-leg contracts on one liquid underlying—using QQQ/USD as
the reference deployment—with one unchanged engine/Raft group per contract. The off-ledger
[`options-pricer`](./options_ledger/README.md) computes Black-Scholes marks, bid/ask IV, Greeks and
the QQQ/USD stress checkpoint, publishes NATS mark/IV/Greeks views and serves the bounded
`/v1/chain` and `/v1/surface` read models.

The options BFF adds a ledger-only options target to [`order_system/`](./order_system/README.md),
native `/options/v1` account, position, margin, chain and order reads, and a signed `/eapi/v1`
Compatible REST subset. `options-expiry` and `options-risk` handle deterministic expiry
settlement and health-triggered forced close with the insurance/shortfall waterfall; risk and
expiry run as batched children under one `options-worker-supervisor` pod per cell, so adding a
strike or date replaces only the affected configuration and worker. Each contract caches its
replicated spec for 30 seconds and short-circuits once settled, keeping large chains from turning
idle polling into one ledger read per contract per tick.

New contract engines register with the market-data service, which adds their feeds, WebSocket
streams and TDengine history without a restart. Option writers post stress-based margin and may
lever short positions up to the policy caps (5× standard / 8× market maker); long options are paid
in full and premium is never used as the margin base. The terminal is chain-first: expiry and
strike filters, a windowed 500-strike two-sided call/put chain, contract/underlying charts, live
WebSocket book and tape with BFF fallback, a margin/leverage ticket, add-margin/collateral flow,
positions/orders/exercise history and a phone bottom sheet. The selected contract rides the shared
terminal `/md/ws` and the account/order feed uses `/private/stream`; only the live browser tab
holds those sockets.

Pricing, IV, Greeks and marks stay off-ledger; expiry, auto-exercise and cash settlement are
deterministic ledger operations. Daily dates materialize as `<target>-<YYMMDD>` supervisor shards.
`placement.templateShard` separates the clone template from the generated prefix, and
`SymbolShard.spec.workloadName` lets a catalog rename adopt existing StatefulSets, Services and
PVCs instead of recreating per-contract engine state. After a date is delisted and its retention
window elapses, its catalog CRs and date shard are removed; a retired template is paused. A removed
target or engine shard cannot strand expired-chain orders: the dispatcher still claims and
terminalizes pending cancel/submit/amend outbox records for halted or past-cutoff contracts without
an engine write, and `options-expiry` discovers contracts missing from its rendered worker config
from the ledger catalog. The
options ledger's copy-on-write snapshots, indexed reads and history pages are validated at
100k/1M positions in the [acceptance table](./docs/options/OPTIONS_LEDGER_ACCEPTANCE.md).
Combos/RFQ, American exercise, physical delivery and portfolio margin are deliberately later
phases.

### 🔭 Expiry and settlement outlook

V1 already runs the full expiry lifecycle as deterministic, restart-safe ledger operations:
cutoff/close-only → expiry halt and working-order cancellation → source-quorum settlement price
with published evidence → ITM auto-exercise → exact cash postings, fees and insurance/shortfall
waterfall → immutable settlement record, delisting and retention cleanup. Daily dates materialize
and retire through the same operator and supervisor shard. The forecast below is directional and
is tracked as a planning slate in [`TODO.md`](./TODO.md) (not a release commitment):

| Horizon | Focus | Direction |
|---|---|---|
| **Now — V1 baseline** | Single-leg European cash settlement | Daily expiry rotation, close-only/expiry halt, source-quorum settlement, auto-exercise, zero-sum cash postings, insurance/shortfall waterfall, settlement evidence and tombstone retention |
| **Next — P2 forecast** | Settlement transparency and operator tooling | Publish and monitor settlement-index sources/quorum/fallback, add missing-source/dispute/recovery drills and alerts, expiry/settlement notifications and terminal previews (expected intrinsic, exercise/settlement history), cash-secured put policy, large-chain expiry/settlement soak and options-ledger user-range sharding |
| **Later — P3 forecast** | Product depth | Multi-leg/combo exercise and settlement netting with RFQ/block/combo execution, American exercise or physical delivery if product demand requires it, options on futures/perpetuals and multi-underlying chains, portfolio/SPAN cross-product margin and on-chain mechanics |

<p align="center"><strong>📈 Options architecture</strong></p>

<p align="center">
  <a href="./docs/options/options-system-architecture.html"><img src="./docs/options/options-system-architecture.svg" alt="Options architecture: chain-first terminal and BFF, an options ledger per underlying, dispatcher and ingestor, one 3-voter engine per contract in a packed supervisor family shard, off-ledger pricer and risk, supervisor-managed expiry/risk workers, market-data discovery and the Kubernetes control plane" width="1000"></a>
</p>

<p align="center"><em>Options reuses the same pattern: one unchanged 3-voter engine group per contract packed into a 3-pod supervisor family shard, a separate options ledger per underlying, and one dispatcher/ingestor pair. Pricing, mark and IV stay off-ledger; risk/expiry and the dispatcher/ingestor/bridge run under one combined worker-supervisor pod per cell. 🖼️ <a href="./docs/options/options-system-architecture.html">Open the interactive diagram</a> · <a href="./docs/options/OPTIONS_SYSTEM_DESIGN.md">Options design</a>.</em></p>

[Options ledger →](./options_ledger/README.md) ·
[Architecture and V1 design →](./docs/options/OPTIONS_SYSTEM_DESIGN.md) ·
[Live-contract billboard (read model) →](./docs/CONTRACT_BILLBOARD.md) ·
[Trading UI →](./docs/options/OPTIONS_TRADING_UI.md) ·
[Compatible API →](./docs/API_REFERENCE.md) ·
[Margin and writing leverage →](./docs/options/OPTIONS_MARGIN_AND_LEVERAGE.md) ·
[Options survey summary and decisions O1–O12 →](./docs/options/OPTIONS_SYSTEM_SURVEY.md)

### Options components

| Component | Role |
|---|---|
| [`options_ledger/`](./options_ledger/README.md) | Raft ledger: contracts, USD collateral/holds, signed positions, risk policy/checkpoint/mark, premium/IM reservation, intents/outbox and expiry settlement |
| `options-dispatcher` | Sole engine writer: claims outbox records under a replicated lease, groups by target and coalesces one engine `Batch` per page |
| `options-ingestor` | Ordered fill/lifecycle ingestor (`ApplyOptionEvents`), one loop per target in `--ingest` mode |
| `options-bridge` | Spot escrow ↔ options collateral worker: deposit/withdraw, reconciliation, stuck-transfer reporting and the `bridge_not_backed` gate |
| `options-cli` | Contract/account/position/risk/settlement admin, membership, stats, state digest and pending-outbox reads |
| `options-worker-supervisor` | Runs one `options-risk` and one `options-expiry` child per cell (per-contract terms in rendered config), restarts failures with bounded backoff and serves `/health`, `/ready`, `/processes` |
| [`trading_terminal/`](./trading_terminal/README.md) | Chain-first options page: windowed chain, contract/underlying chart, live book/tape, margin ticket, add-margin flow and mobile sheet |
| [`k8s_control_plane/`](./k8s_control_plane/README.md) | `OptionLedgerService` cell, contract-family/discovery gate, listing/expiry status and option backup |
| Contract-family supervisor | Reuses the existing `supervisor` mode with one 3-pod shard per underlying/capacity bucket, one single-symbol engine child per contract per pod, and `processes.json` add/remove for daily expiry rotation; dedicated shards stay available for hot or single contracts ([grouping note](./docs/options/OPTIONS_ENGINE_GROUPING.md)). |

![Live QQQ/USD options terminal](./docs/options/trading-terminal-options.png)

*Live QQQ/USD options terminal on the OrbStack quickstart: daily expiry chains centered on the live index, chain/book switch, mark/Greeks strip and ledger-backed ticket.*

<a name="perpetual-service"></a>
## ♾️ Perpetual service

The perpetual service is a complete isolated-margin perpetual exchange. It owns collateral,
positions and risk in a **separate Raft group** from spot, so perp traffic, snapshots, wire upgrades
and failures do not touch spot balances. USDT moves between the two ledgers only through an
idempotent, crash-resumable collateral bridge.

<p align="center">
  <a href="./docs/perp/perp-ha.html"><img src="./docs/perp/perp-ha.png" alt="Perpetual service architecture with HA modes per component" width="1000"></a>
</p>

<p align="center"><em>Perpetual service with HA modes on each component. <a href="./docs/perp/perp-ha.html">Open the interactive diagram</a>.</em></p>

### End-to-end lifecycle

```text
spot USDT balance
      │  perp-bridge: deposit
      ▼
perp collateral account ── PlacePerpIntent (reserve isolated margin + submit outbox)
      │                              │
      │                              ├─ perp-dispatcher (sole engine writer, ClaimOutbox lease)
      │                              │      └─ engine Batch (limit/market, reduce-only, amend)
      │                              │               └─ BindPerpOrder (engine sequence)
      │                              ▼
      │                       perp-ingestor / D21 router (ordered events)
      │                              └─ ApplyPerpEvents / ApplyPerpPostings
      ▼
position + margin + entry/realized/unrealized PnL
      │
      ├─ perp-mark ──► mark/index, price bands, TP/SL triggers
      ├─ perp-funding ──► cumulative funding index, chunked sweeps
      └─ perp-liquidator ──► auction, engine-order ADL, insurance backstop
```

A normal placement returns a durable pending intent from the BFF; the dispatcher performs the only
engine write and binds the sequence; the ingestor applies fills in engine log order. A fill moves
the order hold into position margin, updates the price-weighted entry and realized PnL, and releases
margin proportionally on a partial close (a full close releases the entire margin claim). A
reduce-only order cannot flip the position, and sibling reduce-only volume is reserved through a
derived `(user, instrument, side)` index.

### Margin and risk

- **Isolated margin v1.** Each `(user, instrument)` position has its own margin; one position cannot
  spend another's collateral. Leverage is set per instrument and bounded by maintenance-margin
  tiers.
- **Exact position maths.** Entry price and PnL use 18-decimal `Fixed` values. The ledger tracks
  entry, realized and unrealized PnL, liquidation price from the maintenance-margin tier, initial
  margin, incremental open interest and position counts.
- **Instrument controls.** Price/qty ticks, leverage tiers, fees, position/order caps, a price band,
  funding parameters and an insurance pool are replicated configuration, not local policy.
- **Order shapes.** Base-volume limit and market orders, reduce-only closes/reduces, and amend are
  supported. Stop/trailing/pegged/iceberg/quote-volume shapes are rejected on the perp intent path
  because the ingestor binds exactly one engine sequence per order; stop-shaped protection is handled
  by mark-based TP/SL conditionals.
- **Risk gates.** The BFF rejects a stale, unhealthy or out-of-band mark before the ledger or engine
  write; a market whose spot escrow is under-backed rejects new risk-increasing orders with
  `bridge_not_backed`. Reduce-only orders and cancels continue.

### Mark price, funding and liquidation

- **Mark (`perp-mark`).** Aggregates live quotes from major venues (OKX, Bybit, Gate.io and others) (or a normalized
  file/mock), applies source quorum, outlier, staleness and deviation guards, and computes the
  three-reference `median(P1, P2, P3)` with a basis EMA, funding-time basis and contract reference.
  It publishes `<prefix>.mark.<instrument>` over Core NATS and `GET /v1/mark/{id}`; the market-data
  service turns it into the public `markPrice` stream. Publishing, the mark-trigger/checkpoint
  worker and the `--risk-ms` snapshot task run independently, so a slow ledger call cannot delay the
  next published mark. Normal placements and fills carry **no mark**; only risk/trigger decisions
  carry the mark and epoch they used.
- **Funding (`perp-funding`).** Computes `clamp(venue_rate + interest, ±cap) * interval / 8h`, the
  next cumulative price-weighted index, and drives `BeginFundingSweep` / `SettleFundingChunk` /
  `EndFundingSweep`. A restart resumes from `last_chunk + 1`; a payer is capped at its margin and the
  funding-account shortfall is covered at `EndFundingSweep` by the insurance/ADL waterfall. The
  default chunk is **10,000 positions**, so a 1M-position epoch is 100 entries.
- **Liquidation (`perp-liquidator`).** Pages `GetLiquidatable`, sizes a partial-first close and
  submits `StartLiquidationAuction` with a deterministic decision id, mark epoch and position
  sequence. Per-instrument (`--budget`), per-cell (`--cell-budget`) and quote-notional
  (`--notional-budget`) caps are exact: each decision's notional is reserved before the write and
  refunded if the ledger rejects it, and up to 128 decisions ride one `PerpCommand::Batch`.
- **ADL and the backstop.** Before the liquidation IOC, the ledger creates engine-order ADL
  counterparties at the bankruptcy price from a derived `(instrument, side)` rank index, then an
  insurance-vault backstop order for any residual. The counterparty foregone profit absorbs the
  deficit, so a matched auction settles at current equity without an insurance draw. `perp-liquidator`
  sweeps unfilled auction orders after `--risk-order-ttl-ms` (default 60 s).
- **Waterfall.** An unfilled auction falls back to the grouped insurance pool → ADL margin clawback
  for profitable positions → pro-rata socialized loss. `FundInsurance` seeds a pool; the terminal
  shows funding, insurance, open interest, margin ratio and ADL rank.

### Mark-based TP/SL

`PlacePerpConditional` stores a mark-triggered take-profit or stop-loss with its own hold and a
per-instrument ordered trigger index. `TriggerPerpConditional` logs a bounded, idempotent decision
carrying `mark_epoch`, `mark` and `position_seq`, then reuses the hold and pushes an ordinary submit
through the outbox. A stale mark/position or an uncrossed mark is rejected before mutation; a
duplicate decision id is idempotent; a second decision for an already-triggered conditional
conflicts. The terminal's Positions tab places full-size mark TP/SL, the ticket has a conditional
mode, and the conditional-orders tab lists and cancels them.

### Collateral bridge

`perp-bridge` moves USDT from a spot user to a reserved spot escrow user and then credits perp
collateral (deposit), or debits perp collateral and pays the spot user from escrow (withdrawal). The
perp side is a durable `BridgeTransfer` table; every leg is idempotent and namespaced external refs
leave the spot ledger image untouched. A crash between any two legs resumes without double-moving
funds. The worker records `spot_escrow` versus perp liability every reconciliation and exposes
pending/failed/stuck transfers; the BFF wallet transfer flow and the terminal Wallet page use it.

### Perpetual components

| Binary / crate | Role |
|---|---|
| [`perp_ledger/`](./perp_ledger/README.md) | Raft ledger: instruments, collateral, positions, margin/risk, funding, conditionals, liquidation/ADL, bridge transfers, bindings and snapshots |
| `perp-dispatcher` | Sole engine writer: claims outbox records under a replicated lease, groups by target, one engine `Batch` + one ledger `Batch` per claimed page |
| `perp-ingestor` | Ordered fill/lifecycle ingestor; `PerpIngestorSet` covers many targets and the D21 `PerpRouter` splits cross-cell fills into idempotent postings |
| `perp-mark` | Multi-venue index/mark publisher, NATS `markPrice` source, optional checkpoint and the live TP/SL trigger worker |
| `perp-funding` | Funding-rate producer and chunked sweep driver |
| `perp-liquidator` | Liquidation auction proposer with exact per-instrument/cell/notional budgets |
| `perp-bridge` | Spot escrow ↔ perp collateral worker with reconciliation and the `bridge_not_backed` gate |
| `perp-cli` | Read/admin CLI: instrument setup, accounts/positions, funding, liquidations, risk orders, backstop, pending outbox, membership |

![Perpetual trading terminal with mark/index strip, positions and collateral wallet](./docs/perp/trading-terminal-perp.png)

*The shared terminal in Perpetual mode: mark/index strip, funding countdown, margin/risk cards, positions with ROE and a reduce-only close, TP/SL editor and conditional-orders tab.*

The browser/partner-facing perpetual REST and public WebSocket contract is in the
[Product API reference](./docs/API_REFERENCE.md#4-perpetual-bff). Internally, the gRPC `LedgerApi`
uses a protobuf envelope with versioned postcard payloads: `GetUserState` returns one coherent
per-user view for the BFF, while the JSON `Read` surface covers stats, instruments, positions,
risk, liquidations, funding, insurance, conditionals, targets, bindings, bridge state, outbox and
lease statistics. See [`perp_ledger/README.md`](./perp_ledger/README.md) for the full key and
command reference.

Run it with `./scripts/demo-perp-mvp.sh` (or `MVP_SMOKE=1 ./scripts/demo-perp-mvp.sh` for a full
self-test) or `./scripts/demo-local-mvp.sh --terminal` for spot + perpetual with the terminal.
Design and operations docs:
[Perpetual docs](./docs/perp/README.md) ·
[V1 contract spec](./docs/perp/PERPETUAL_V1_CONTRACT.md) ·
[capacity budget](./docs/perp/PERPETUAL_CAPACITY_BUDGET.md) ·
[design record](./docs/perp/PERPETUAL_DESIGN.md) ·
[MVP walkthrough](./docs/perp/PERPETUAL_MVP.md) ·
[mark price](./docs/perp/MARK_PRICE.md) ·
[liquidation and funding](./docs/perp/LIQUIDATION_AND_FUNDING.md).

<a name="spot-service"></a>
## 💱 Spot service

The spot service is the balance-owning foundation: a deterministic matching engine per symbol, a
separate Raft ledger for balances/holds/order intents, and a ledger-only order-entry contract. It is
implemented and exercised end to end, including three-voter failover, exact fee settlement,
reconciliation and the shared backup/restore drill. The browser/partner REST and public WebSocket
contract is in the [Product API reference](./docs/API_REFERENCE.md#3-spot-bff).

### Spot order lifecycle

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
not hold balances: the spot ledger freezes the trading asset before the engine write and settles
the exact maker/taker fees from that freeze.

[![Order system, clearing and match engine — ledger integration](./docs/order-clearing-engine.png)](./docs/order-clearing-engine.html)

*Spot order entry, clearing/settlement and the matching engine, with the ledger as the balance
authority. [Open the interactive diagram](./docs/order-clearing-engine.html).*

### What the spot service owns

- Double-entry, in-memory accounts with available/held buckets, deposits, withdrawals, reserves,
  releases, transfers and order intents. Balances can never go negative; each asset sums to zero.
- The intent/outbox lifecycle: `PlaceIntent`, `CancelIntent`/`AmendIntent`, bind/reject/expire,
  `SettleFill`, atomic `SettleBatch` and ordered `ApplyEngineEvents`.
- Coalesced placement (wire 6): concurrent `Submit`s become one `LedgerCommand::Batch`; up to eight
  entries ride one WAL append/fsync, and `SubmitBatch` carries 1..=128 commands as one RPC/entry.
- A claim/lease outbox dispatcher as the sole engine writer, with burst-safe quarantine: a record is
  quarantined only after a prior replicated claim, so a merely queued record is not destroyed.
- A replicated engine cursor stored in the same Raft entry as the postings, plus an ingestor that
  blocks on an unknown sequence or overflowed field instead of skipping it.
- `/health`, `/ready`, `/metrics` and an embedded console on `--status-addr`; per-target ingestor
  Lease and HPA in Kubernetes; `ledger-cli reconcile` against the engine.

### Spot components

| Component | Role |
|---|---|
| [`ledger/`](./ledger/README.md) | Spot asset ledger: accounts/holds, order intents/outbox, settlement, snapshots, dispatcher and ingestor |
| `dispatcher` | Outbox recovery worker and sole engine writer |
| `ingestor` | Ordered engine-event consumer; applies fills/lifecycle and advances the cursor |
| [`order_system/`](./order_system/README.md) | Shared BFF: spot placement/cancel/amend, wallet, freeze estimates and events |
| [`match_engine/`](./match_engine/README.md) | Per-symbol matching engine and Raft group |
| [`market_data_system/`](./market_data_system/README.md) | Book/trade feed and TDengine-backed history |
| [`trading_terminal/`](./trading_terminal/README.md) | Shared terminal in Spot mode: live book/tape, chart, ticket and wallet |

![Spot trading terminal with order book, trade tape and live candles](./docs/spot/trading-terminal-spot.png)

*The shared terminal in Spot mode: market-data-fed ladder, trade tape, history-seeded chart and the ledger-backed wallet.*

Run it with `./scripts/demo-local-mvp.sh --terminal` (spot + perpetual stack, terminal at
`http://127.0.0.1:24900`), `./scripts/demo-pair.sh` (two engines + order desk) or
`./scripts/test-cluster.sh` (four-node engine cluster and membership drill). See
[`ledger/README.md`](./ledger/README.md) for node, dispatcher and ingestor commands, and the
[Spot docs](./docs/spot/README.md) for fee deduction, recovery, scaling and design notes.

<a name="grid-trading-service"></a>
## 🧮 Grid trading service

Grid trading is an **active product track** built on the spot ledger's strategy sub-accounts and the
pure deterministic [`grid-core/`](./grid-core/README.md) state machine. The BFF `/api/v1/grids`
routes and the Spot Grid terminal workspace (`?view=grid`) are live for existing spot targets
(GBP/USD, SPYI/USD and XAU/USD): the terminal follows the standard spot-grid workflow with a live
`1s/1m/5m/15m/30m/1H/4H/1D` chart, MA/EMA/BOLL/VWAP overlays and grid-level overlay, a numbered
create ticket with indicative profit/order-size previews, and a
filterable **My Grids** portfolio with lifecycle actions and live add/take funds. Fill-driven
replenishment, replicated admission controls, the stateless grid observer, interactive chart range
handles, per-strategy orders/fills/PnL/transfers detail, dedicated `GRID_*` stream frames,
revisioned TP/SL editing, drain/close alerts and shared bot widgets are implemented; control-plane
rollout (#69e) and public grid API assurance (#69f) remain in progress; see the
[functional spec](./docs/grid/GRID_TRADING_FUNCTIONAL_SPEC.md),
[architecture design](./docs/grid/GRID_TRADING_ARCHITECTURE.md) and
[implementation plan](./docs/grid/GRID_TRADING_IMPLEMENTATION_PLAN.md).

<p align="center"><strong>🧮 Grid trading architecture</strong></p>

<p align="center">
  <a href="./docs/grid/grid-trading-architecture.html"><img src="./docs/grid/grid-trading-architecture.svg" alt="Grid trading service architecture: native grid API and terminal to stateless order-system BFF, three product-ledger cells owning strategy accounts or positions, grid state and outbox, existing dispatchers, engines and ingestors running atomic fill settlement through shared grid-core, grid-observer reading public market data and submitting evidence-bearing decisions, and the control plane extending existing product release trains" width="1000"></a>
</p>

<p align="center"><em>Product-ledger-native grid architecture (Option C): each product ledger owns strategy sub-accounts, grid state, child intents and the atomic fill hook through shared deterministic <code>grid-core</code>; existing dispatchers and ingestors remain the only engine path, <code>grid-observer</code> submits evidence-bearing decisions, and the control plane extends existing product release trains. Target design: the spot ledger/BFF/terminal MVP, fill-driven replenishment, admission controls and stateless <code>grid-observer</code> are implemented; perp/delivery adapters remain in progress. 🖼️ <a href="./docs/grid/grid-trading-architecture.html">Open the interactive diagram</a> · <a href="./docs/grid/GRID_TRADING_ARCHITECTURE.md">Architecture design</a>.</em></p>

![Live OrbStack Spot Grid terminal with GBP/USD range chart, spot-grid create ticket and active grid portfolio](./docs/grid/trading-terminal-grid.png)

*The live OrbStack Spot Grid workspace: `/md/klines` chart with MA/EMA/BOLL/VWAP and grid/TP/SL
overlays, the spot-grid create ticket, and the active GBP/USD strategy in **My Grids**.*

<a name="shared-foundation-for-all-services"></a>
## 🧱 Shared foundation for all services

Everything below is shared by the spot, perpetual, options and delivery-futures services. The
services differ in their ledger, order intent type and risk model, not in the matching,
market-data or operations foundation.

| Component | What it provides | Used by | README |
|---|---|---|---|
| [`match_engine/`](./match_engine/README.md) | Deterministic price-time book, full order-type lifecycle, exact 18-decimal arithmetic, Raft/WAL/snapshots, replicated events and the market-data tap | All four — one engine group per symbol per service | [Engine](./match_engine/README.md) |
| [`market_data_system/`](./market_data_system/README.md) | Aeron/NATS/JSONL consumer, exchange-style WebSocket streams, TDengine historical bars and the public `markPrice` stream | All four — spot and option book/trades, perp and delivery mark/index | [Market data](./market_data_system/README.md) |
| [`order_system/`](./order_system/README.md) | Stateless order-entry BFF/WebUI with spot, perp, options and delivery targets, wallet bridge, positions, native `/delivery/v1` reads and borrowed exchange-style `/api/v3` + signed `/eapi/v1` REST subsets | All four | [Order desk](./order_system/README.md) |
| [`trading_terminal/`](./trading_terminal/README.md) | React/TS exchange-style terminal with Spots/Perpetuals/Delivery/Options/Wallet pages, one public plus one private socket, delivery contract strip, chain-first options page, chart, positions and conditional orders | All four | [Terminal](./trading_terminal/README.md) |
| [`liquidity-rs`](https://github.com/raymondshe/liquidity-rs) | Liquidity solution for the spot, perpetual and options markets | Spot, Perpetual, Options | [Liquidity](https://github.com/raymondshe/liquidity-rs#readme) |
| [`k8s_control_plane/`](./k8s_control_plane/README.md) | CRDs, Lease-elected operator, rendering/rollouts, `LedgerService`, `PerpLedgerService`, `OptionLedgerService`, `DeliveryLedgerService`, market data, order systems, terminal and signed backups | All four | [Control plane](./k8s_control_plane/README.md) |
| [`match_engine::store`](./docs/STORAGE.md) | Segmented WAL, atomic snapshots, recovery and the portable backup/verify/restore bundle with service state digests | Engine and all four ledger services (backup kinds cover spot/perp/options) | [Storage](./docs/STORAGE.md) · [Backup drill](./docs/RAFT_BACKUP_RESTORE.md) |
| [`shared/service/`](./shared/service/) | `matchengine-service`: Kubernetes `Lease` client/manager, SIGTERM/Ctrl-C drain, `now_ms` and the Origin/action-header guard | Engine, all four ledgers, order desk and market-data service | [Shared components](./docs/SHARED_COMPONENTS.md) |
| [`shared/ledger-kit/`](./shared/ledger-kit/) | `matchengine-ledger-kit`: versioned wire framing, generic Raft gRPC transport (unchanged per-product proto packages), submit coalescer, redirect/bootstrap helpers and collateral-bridge state machine | All four ledger crates | [Shared components](./docs/SHARED_COMPONENTS.md) |

### Matching engine

- **Price-time priority** with GTC, IOC, FOK, GTD, Day, market, market-to-limit, post-only, iceberg,
  stop-market, stop-limit, trailing-stop and pegged orders, plus self-trade prevention.
- **Amend/cancel priority rules:** same-price reductions keep time priority; price or size increases
  re-queue under a new sequence.
- **Asset-aware fees:** maker/taker rates, rebates and exact notional; crypto/FX default to
  received-asset fees, ETF/equity settle in quote. Base or quote volume with tick/lot enforcement.
- **Exact 18-decimal fixed point** from API input through matching, events, snapshots and the
  market-data feed — no `f64` in the matching path.
- **Raft and durability:** OpenRaft 0.10 over gRPC with Pre-Vote and leadership transfer; segmented
  checksummed WAL with selectable fsync; atomic snapshots with snapshot + WAL-tail recovery; batch
  writes and duplicate-id dedupe.
- **Events and reads:** `POST /events` cursors/long-poll, gRPC `StreamEvents`, leader-consistent
  `local_lease` reads with `ReadIndex` fallback, follower reads and per-node write admission.
- **Backup/restore:** one portable node-directory bundle (SHA-256 file checksums + logical state
  digest) works for the engine, spot ledger and perp ledger; see
  [`docs/RAFT_BACKUP_RESTORE.md`](./docs/RAFT_BACKUP_RESTORE.md).

### Market data and historical bars

- **Deterministic feed:** leader-gated shadow book, BBO, depth snapshots/deltas, lifecycle events,
  OHLC bars and a compact binary wire format (v7) with a strict reference decoder.
- **Transports:** feature-gated Aeron (streams 2001–2007 plus the stream-2010 snapshot request) and
  direct NATS; the standalone service also accepts JSONL for replay.
- **Exchange-style WebSocket:** `<symbol>@bookTicker`, `@trade`, `@depth`, `@kline_*`, `@markPrice`
  and status streams; live `UNSUBSCRIBE`/`SUBSCRIBE`, conflation, connection/subscription/byte
  budgets and a 4,096-client fan-out run. Options markets use `/market` and `/public` aliases plus
  the private listen-key `/private/stream` feed documented in
  [`OPTIONS_WEBSOCKETS.md`](./docs/options/OPTIONS_WEBSOCKETS.md).
- **TDengine history:** sparse traded `1s` bars plus `1m`/`5m` rollups, read-time `INTERVAL` for
  coarser bars, exact decimal text end to end, per-symbol writer Leases, REST tail repair and
  `/klines` / `/bars` / WS replay. See [`docs/HISTORICAL_BARS.md`](./docs/HISTORICAL_BARS.md).

### Order entry and terminal

The BFF is stateless and serves every user: a target list describes each engine/symbol, with
optional `ledgerAddr` (spot), `perpLedgerAddr`/`perpInstrument`/`perpTarget` (perpetual),
`optionsLedgerAddr`/`optionsContract`/`optionsTarget` (options) or
`deliveryLedgerAddr`/`deliveryContract`/`deliveryTarget`/`deliveryMarkAddr` (delivery). Spot
targets use ledger-only entry by default; perp targets reserve margin through `PlacePerpIntent`;
delivery targets reserve base-coin collateral through `PlaceDeliveryIntent` and enforce contract
status plus mark health/freshness/price-band gates. A one-second target cache protects the engine
from per-client polling, while the terminal reads the book and tape from the market-data WebSocket.
The React terminal is one SPA with **Spots / Perpetuals / Delivery / Options / Wallet** pages: a
exchange-style book, chart, ticket, wallet transfers, a Positions/conditional-orders view, the
date-qualified delivery workspace and the chain-first options workspace. Order entry goes through
the BFF; the browser never calls engine `/write`.

The terminal keeps one public `/md/ws` (or the optional `/mdopt/ws` options-cell fallback) plus
one private socket at a time. A 2-second `LiveTabProvider` lease elects one visible/interacted
browser tab; background tabs release the feeds and show a standing-by notice with a **Use here**
takeover button. User id, view, market and filters persist across reloads, a changed bundle shows
an explicit Reload notice instead of reloading mid-session, and leaving Options strips its query
parameters. The Wallet page reuses the desk private stream on its perp target for pushed perp and
shared spot balances and live positions/risk, shows delivery collateral and base-coin bridge
transfers on its Delivery account, reconciles options collateral and pending transfers
adaptively, and the options ticket quotes margin on demand with submit-time stale-risk retry. The
browser exposes `data-live-tab` and `data-private-sockets` for diagnostics.

### Kubernetes control plane

- Eighteen `matching.io/v1` CRDs: seventeen control-plane kinds — sixteen desired-state kinds
  including `LedgerService`, `PerpLedgerService`, `DeliveryLedgerService`, the options catalog
  (`OptionUnderlying`, `OptionExpiry`, `OptionSeries`, `OptionsRiskPolicy`, `OptionLedgerService`),
  `MarketDataService`, `OrderSystem` and `TradingTerminal`, plus the operator-written
  `LiveContract` read model — and the auxiliary `MarketDataRegistration` CRD read by market data.
  Desired state lives in the Kubernetes API server, never in etcd directly.
- A Lease-elected operator applies/prunes workloads, bootstraps Raft, applies symbol config, rolls
  one pod at a time behind quorum/release/capacity gates, retains expired PVCs for a bounded
  window, and performs cross-shard cutover/rollback. It also projects a `LiveContract` read model
  per spot, perpetual and option contract (terms, engine/feed/ledger references, grouping, phase,
  readiness and a monotonic revision), writing only changed documents. Option contracts also carry
  a per-family `group` block (phase, close-only flag and chain revision) that the terminal, market
  data and workers use to refresh only the affected family, plus an immutable settlement block and
  a delisting tombstone that is pruned after retention.
- Perp cells get a dedicated engine shard, a `PerpLedgerService` StatefulSet, dispatcher/ingestor/
  bridge Deployments, an instrument bootstrap ConfigMap, HTTP status probes, a scraped `/metrics`
  listener and a read-only `/console/`; options cells get an `OptionLedgerService` with the same
  probes/console, per-contract workers and a discovery-gated feed; spot cells get a `LedgerService`
  with optional ingestor/dispatcher workers and per-target Lease/HPA; delivery cells get a
  `DeliveryLedgerService` StatefulSet, contract bootstrap and worker ConfigMaps, a per-cell
  worker-supervisor pod for dispatcher/ingestor/bridge/mark/expiry/liquidator, and API/mark/console
  Services with `/health`/`/ready`/`/metrics` probes.
- Read-only spot, perpetual, options and delivery ledger consoles are served by each ledger's status
  listener and linked from the manager via `spec.consoleHost` (or the delivery console API proxy);
  only the spot console keeps the guarded admin actions.
- Signed backup/drill bundles, a manager GUI, the observability stack (metrics-server, Prometheus
  bridge, Grafana, Loki) and the reference acceptance matrix are in place.
- Per-expiry options shards are named `<target>-<YYMMDD>` and may pin `spec.workloadName`, so a
  catalog rename such as `quick-options` → `quick-options-261225` keeps the live StatefulSet,
  Services and PVCs and does not reset per-contract engine state; expired dates are retired with
  their symbols and date shard after the ledger reports `Delisted` and the retention window
  elapses.
- The manager maps internal lowercase CR/engine names to canonical display labels through
  `symbolLabels` on `/api/v1/catalog`: spot `GBP-USD`, perpetual `BTC-USDT-PERP`, delivery
  `BTC-USD-261225`, and options `QQQ-261225-500-C` (`BASE-YYMMDD-STRIKE-C|P`). Every manager
  request carries an `X-Request-ID`
  that is accepted or generated at the edge, echoed on the response, logged with
  method/path/status/latency, stored on audit rows and error bodies, and forwarded through the
  engine/ledger console proxies.

![Kubernetes control plane manager GUI](./docs/kubernetes-control-plane.png)

*The manager GUI: shard catalog, placement/validation, per-shard release/capacity gates, backup
status, upgrades and engine-console links, alongside market-data, order-system, spot, perpetual,
delivery, options and terminal views.*

<a name="architecture"></a>
## 🏗️ Architecture

This project extends the
[example-raft-kv](https://github.com/datafuselabs/openraft/tree/main/example-raft-kv) with persistent
storage, a gRPC transport and a live market-data path. Each service is a set of independent Raft
groups: one group per spot symbol engine, one per perpetual symbol engine, one per option contract
engine, one per delivery contract engine, one spot ledger group, one perp ledger group, one
options ledger group per underlying and one delivery ledger group per collateral coin (plus
per-cell groups when the D21 router is sharded).

<p align="center"><strong>🏗️ Spot and perpetual architecture</strong></p>

<p align="center">
  <a href="./docs/matchengine-raft-spot-perp.html"><img src="./docs/matchengine-raft-spot-perp.png" alt="matchengine-raft spot and perpetual platform: shared order BFF, separate spot and perp Raft ledgers and engines, NATS market-data bus, market-data service and TDengine, and the Kubernetes control plane" width="1000"></a>
</p>

<p align="center"><em>Spot and perpetual run separate Raft ledgers and symbol engines; the outbox dispatcher is the sole engine writer, and NATS carries engine and mark frames to the market-data plane. 🖼️ <a href="./docs/matchengine-raft-spot-perp.html">Open the interactive diagram</a>.</em></p>

<p align="center"><strong>⚙️ Runtime architecture</strong></p>

<p align="center">
  <a href="./docs/matchengine-raft-runtime.html"><img src="./docs/matchengine-raft-runtime.png" alt="Three-voter match engine runtime with order-desk and market-data tiers" width="1000"></a>
</p>

<p align="center"><em>Three-voter engine cluster, order-desk tier shared by user ID, and the leader-gated feed fanned out to stateless market-data instances.</em></p>

Peer-to-peer Raft RPCs, the trusted-service `MatchEngineApi`, and the `EventService` stream use gRPC
on `port + 1000`; the public application/management JSON API stays on `--http-addr`. The spot, perp,
options and delivery ledgers each expose their own gRPC API and wire/snapshot version. The BFF and
clearing workers use gRPC; `MATCHENGINE_HTTP_WRITES=0` closes the JSON order-write routes once
clients have migrated.

**Runtime notes.** `RAFT_CORE_WORKERS` moves RaftCore and the state-machine worker onto a dedicated
runtime in the engine and all four ledger binaries; leader-consistent reads default to `local_lease` with a `ReadIndex` fallback while `/read`
stays local; and market-data egress uses a bounded `try_send` off the consensus path, so a slow
subscriber never blocks `apply`. On the spot path, the BFF commits a `PlaceIntent` and returns `202`
as soon as the reservation is durable; on the perp path it commits a `PlacePerpIntent` with margin
reserved; on the delivery path it commits a `PlaceDeliveryIntent` with base-coin collateral
reserved. The ledger APIs coalesce concurrent submits, encode pooled zero-copy `Bytes` envelopes
with the same postcard wire versions, and the outbox dispatcher (replicated claim/lease) is the only engine writer.
Committed spot order/fill and perp order/fill/transfer history can also be projected asynchronously
to PostgreSQL by the spot `projector` and `perp-projector`. When `PROJECTION_DATABASE_URL` is set,
the BFF serves `/api/v3/allOrders`, `/api/v3/myTrades`, `/fapi/v1/allOrders`, `/fapi/v1/userTrades`
and `/fapi/v1/income` from keyset-paginated SQL history; otherwise those routes use the retained
in-memory windows.

**PostgreSQL history and 2027-01-02 operations status.** Both projectors commit bounded batches
(`--commit-max-entries` 1024, 4 MiB bytes, 1000 ms age) through collapsed per-table lanes and
indexed history reads (`spot_fills_user_order_idx` / `perp_fills_user_order_idx`, a
`target_id`-scoped spot filled-notional join and a numeric income cursor). Deterministic grid
child orders can record timestamp 0; the projectors backfill existing order/fill history from
journal commit times and use projection time for new zero timestamps, so terminal history always
has valid times. The terminal's ten-column History tables size to readable content inside a
horizontal scroll wrapper; History stays request-based (it loads on open/filter change or an
explicit **Refresh**, never background polling). The spot trade simulator sends alternating
marketable IOC orders at the live best quote and the lab's spot market maker quotes around a
static GBP/USD fair anchor inside the competing grid spread, so user 1 receives continuous spot
maker fills that `/api/v3/myTrades?symbol=gbpusd&userId=1` returns newest-first. Routine `delivery-mark`
checkpoint/publish logging is DEBUG with lifecycle/failure recovery at INFO/WARN;
`perp-dispatcher` serves `/health`/`/ready`/`/metrics` with rejection-reason counters, logging
expected crossing rejects at INFO and unexpected rejects at WARN; and `liquidity-rs` makers use
bounded long-polls and lightweight status reconciliation, roughly halving BFF admitted requests and
eliminating unknown-order amend 400s. The OrbStack quickstart lab runs scheduled signed backups
for all 11 targets (manager health `backup ok 11/11 fresh`), while the dedicated history service
exposes audited fail-closed `POST /history/repair` (exact gaps, non-empty input,
`confirm`/`complete`, Lease/fence and `bar_imports`/`bar_revisions` audit); four 2026-12-22
input-loss symbols remain open (`/ready` 503) until authoritative input exists.

<a name="quick-start"></a>
## 🚀 Quick start

The fastest way to see the whole system is the laptop demo: one script starts the ledgers, engines,
BFF, market data and terminal, and the simulators keep the books moving.

| Goal | Start here |
|---|---|
| **⭐ Try spot, perpetual, delivery and options on OrbStack** | [Minimal OrbStack lab](#quickstart-orbstack) or `./scripts/quickstart-orbstack.sh` |
| **⭐ Try spot + perpetual with the terminal** | [`docs/RUNBOOK.md`](./docs/RUNBOOK.md#bare-metal-single-node-demo-no-orbstack) or `./scripts/demo-local-mvp.sh --terminal` |
| **⭐ Try perpetual trading only** | [`docs/perp/PERPETUAL_MVP.md`](./docs/perp/PERPETUAL_MVP.md) or `./scripts/demo-perp-mvp.sh` |
| Inspect a single engine and its HTTP API | [Run the engine](#run-the-engine) below |
| Exercise replication, membership and recovery | [Start a local cluster](#start-a-local-cluster) below |
| Operate a multi-symbol fleet | [`k8s_control_plane/README.md`](./k8s_control_plane/README.md) |
| Understand the design before running anything | [Architecture](#architecture) and [Documentation](#documentation-and-testing) |

<a name="quickstart-orbstack"></a>
### Minimal OrbStack lab: spot + perpetual + delivery + options

`./scripts/quickstart-orbstack.sh` deploys one compact, production-shaped stack into the
`match-quickstart` namespace:

- three spot markets (GBP/USD, SPYI/USD and XAU/USD), one perpetual (BTC/USDT), BTC/USD and ETH/USD
  delivery futures (current + next quarter) and a live QQQ/USD options chain whose daily expiry
  dates are materialized by the control plane;
- one-voter spot, perpetual, delivery (one cell per coin) and options ledgers, with three small
  voters per engine shard;
- one NATS-fed market-data service, one order BFF and one terminal, published on loopback ports
  8080/8099/18081 by the ingress-nginx controller plus a managed Docker front door;
- a live external perp mark (multi-venue: Bybit + Gate and others), delivery mark (spot index; live
  fetch failures stay unhealthy and never publish `mockIndex`), QQQ/USD index (Yahoo with a CNBC
  fallback), SPYI/USD mark (Yahoo, CNBC and Nasdaq; `spyiusd@markPrice@1s`) and XAU/USD mark
  (api.gold-api.com with CNBC fallback; `xauusd@markPrice@1s`), plus perp funding/liquidation
  workers and per-cell delivery worker supervisors;
- a single-node TDengine history store so the terminal can load historical bars;
- the manager and operator console, scoped to that namespace, with links to every embedded ledger
  Web UI.

It needs OrbStack with Kubernetes and roughly 4 GiB of scheduled memory (8 GiB free recommended).
Build the local images once, or after a source change, then start the stack. The script preloads the
digest-pinned base images and builds every target in one `docker buildx bake --load` solve from
`docker/orbstack.Dockerfile`; one shared Rust builder stage with BuildKit cache mounts compiles all
Linux binaries once and the remaining targets add their small runtime layers:

```shell
./scripts/publish-images.sh --build
./scripts/quickstart-orbstack.sh
```

**Open in your browser:**
- **Terminal:** **[http://127.0.0.1:8080](http://127.0.0.1:8080)** (delivery view: `/?view=delivery`)
- **Control plane:** **[http://127.0.0.1:8099](http://127.0.0.1:8099)**
- **Order BFF:** **[http://127.0.0.1:18081](http://127.0.0.1:18081)** (REST/WS API base `/api/v1`)

The script installs the shared `ingress-nginx` controller if needed and starts the detached
`match-quickstart-frontdoor` Docker container (`--restart unless-stopped`) on loopback ports 8080,
8099 and 18081. The three Ingress hosts are in
`k8s_control_plane/deploy/quickstart/ingress.yaml`; the front door rewrites `Host` and `Origin` per
listener so same-origin browser mutations pass the manager and order-system guards, and reuses
HTTP/1.1 keep-alive upstream connections to ingress-nginx. No port-forward shell stays open. `status` reports the front door, `down` removes it, and `--no-forward` (alias
`--no-ingress`) deploys without starting it.

Users 0–9 and dedicated simulator accounts 9001–9003 are funded on the spot ledger with GBP, USD,
XAU, USDT, BTC and ETH. Users 1–4 are reserved for manual traders; user 1 is the clean terminal demo
default, while user 2 is boosted for deep manual/options testing (100,000,000 USD and USDT,
10,000,000 GBP, 10,000 XAU, 1,000 BTC and 10,000 ETH). The SPYI/USD market maker uses account 1000,
funded with 1,000,000,000 USD/USDT, 100,000,000 GBP/SPYI, 100,000 XAU, 10,000 BTC and 100,000 ETH.
External `liquidity-rs`
bots use 9001 (spot/perp/delivery makers), 9002 (trade simulator) and 9003 (options maker), while
the SPYI/USD maker and simulator use 1000. Use the terminal **Wallet**
to bridge USDT to perpetual, BTC/ETH to delivery and USD to options. The Delivery page at
`/?view=delivery` shows the date-qualified BTC/ETH current and next quarter contracts, while the
options chain shows marks, IV, Greeks and stress margin across its live expiry dates.
`./scripts/quickstart-orbstack.sh status` shows the pods and CR phases; `down` deletes the namespace
and demo data while keeping the shared CRDs and built images. The single-node TDengine stores
historical bars; there is no Prometheus/Grafana/Loki stack. This is a first-look lab, not a durable
production cell.

### Laptop demos

```shell
./scripts/demo-perp-mvp.sh               # perp V1: spot ledger + perp ledger + engine + workers + BFF
./scripts/demo-local-mvp.sh --terminal   # spot + perp + market data + terminal at :24900
./scripts/demo-pair.sh                   # two engines + order desk
./scripts/market-data-system.sh          # two engines + market-data WebSocket service
```

To fill the laptop stack's books without clicking, keep the stack running and start one or both
simulators in another terminal:

```shell
python3 scripts/spot-sim.py --bff http://127.0.0.1:24900 --target btcusdt
python3 scripts/perp-sim.py --bff http://127.0.0.1:24900 \
  --mark-url http://127.0.0.1:24980/ready
```

See [the simulator and resource-footprint guide](./docs/RUNBOOK.md#spot-perpetual-and-options-simulators)
for the ladder, position and `ps`/`top` options.

### Run the engine

```shell
cd match_engine
cargo build --release
cargo run --release --bin matchengine-raft -- --id 1 --http-addr 127.0.0.1:21001
```

`protoc` is not required: the build script vendors it. Rust 1.95 or later is required (edition 2024).

### Start a local cluster

```shell
./scripts/test-cluster.sh
```

The script builds, starts a four-node cluster, initialises it, adds learners, changes membership
and reads the book back from every node. Use `--nodes N`, `--base-port`, `--keep`, `--no-fsync`,
`status` and `stop` to control it. See the [runbook](./docs/RUNBOOK.md) for manual startup,
membership changes, failure drills and recovery.

<a name="performance"></a>
## 📊 Performance

Headline numbers from the reference Apple M4 (release profile). Book-only
rows exclude HTTP, Raft and WAL; replicated rows use four in-process loopback voters with WAL fsync
disabled. Methodology, percentiles, durability modes and caveats are in
[`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md).

**Order API latency — canonical 2026-12-27 finish run.** Measured on OrbStack `match-quickstart`
(`liquidity-rs` bots stopped; probe user 3; source `f1e2ade` plus the 2026-12-27 working tree;
order BFF `matchengine-order-system:0.0.41-67finish3`; engine shards
`matchengine-raft:0.0.41-67finish1` with `RAFT_WAL_FSYNC_MS=0`, `MATCHENGINE_ASYNC_WAL=1` and
`RAFT_CORE_WORKERS=2`; spot/perp/delivery ledgers `0.0.41-wait1`, options ledger
`0.0.41-wait2`; HPA at 1 replica for the canonical/wait/options runs and 2 replicas after the
private-WS scale-up). The harness uses one persistent `httpx.Client`, persistent private
WebSockets and separate client processes (`bench_mm_latency.py`: 80 read samples/endpoint,
20 single cycles/product, 12 × 10-order batches; `bench_private_ws_latency.py`: 30
cycles/product). Full provenance, gates, raw-ingress and local write-tail tables are in
[`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md#canonical-hft-gates-and-live-order-api-baseline-2026-12-27).

| Live order-API path | Canonical 2026-12-27 finish result |
|---|---:|
| State p50 — spot / spot `fresh=1` / perp / delivery / options | **0.50 / 0.91 / 0.51 / 0.50 / 0.49 ms** (p99 2.47 / 1.22 / 1.01 / 1.06 / 1.07 ms) |
| Book / backends / option mark / events spot | **0.71 / 0.54 / 0.47 / 0.55 ms** p50 (events p99 1.04 ms, 100-event page; backends p99 10.17 ms host outlier) |
| 16-worker polling — raw `http.client` ingress: state spot / state perp / events spot | **11,114 / 10,424 / 7,841 rps**; p50 **1.17 / 1.31 / 1.70 ms**, p90 **2.10 / 2.21 / 2.84 ms** (raw health floor 1.04/1.84 ms) |
| 16-worker polling — canonical `httpx`: state spot / state perp / events spot | **3,126 / 2,432 / 2,797 rps**; p50 **4.43 / 5.46 / 4.80 ms**, p90 **7.37 / 9.23 / 8.21 ms** (`httpx` health floor 4.69/8.05 ms) |
| Single place — spot / perp / delivery / options | **9.45 / 9.02 / 4.63 / 5.04 ms** p50 (spot/perp bound includes 5 ms REST polling; delivery/options include ticket `wait_ms`; dedicated wait harness place 4.46–5.31 ms p50) |
| Single amend / cancel — spot / perp / delivery / options | **5.49 / 4.99 / 4.93 / 1.52 ms** · **5.59 / 4.93 / 4.51 / 1.35 ms** p50 |
| 10-order batch — delivery / options server-wait bound | **6.45 / 8.98 ms** p50 (p99 9.03 / 11.16 ms); spot/perp HTTP accept 1.79 / 1.66 ms, async all-bound client poll 21.17 / 18.70 ms (harness-inflated) |
| Native options batch cancel (`/options/v1/orders/cancel/batch`) | **6.95 ms p50 / 9.14 ms p99** dedicated run (canonical run 8.69/13.78 with host outlier; 5 contracts, 10 orders); steady accept 80-sample p50 1.45 / p99 5.19 ms |
| Private WebSocket place WS — spot / perp / delivery / options | **5.76 / 5.12 / 7.61 / 1.52 ms** p50; amend WS **5.25 / 5.47 / 5.34 / 0.25 ms**; cancel WS **4.99 / 4.45 / 4.72 / 0.26 ms**; zero missing WS events |
| BFF `bff_outbox_wait` / `bff_ledger` / `bff_total` | **4.19 / 0.30 / 0.85 ms** p50 (p99 10.49 / 1.44 / 8.39 ms) |
| Engine local 5k offered/s (`e2e`, `RAFT_CORE_WORKERS=2`) | service p50 **1.22 ms** / p99 **4.43 ms**; four-node every-append async WAL sequential p50 **12.08 ms** / p99 **18.28 ms** |

The published gates remain mostly **partial**: sequential reads now sit at 0.47–1.06 ms p50
(near the ≤1 ms gate) with rare host p99 outliers; raw-ingress 16-worker state and event polling
meet their targets while the Python `httpx` 16-worker path sits at its client `/health` floor;
options accept meets p50 and 20-sample p99 (80-sample p99 5.19 ms), but waited orders and
batch-cancel p50 remain above target; 5k service p99 (4.43 ms) and four-voter every-append async
WAL/durable p99 are still above their gates. The async spot/perp `place_bound_all` rows in
`bench_mm_latency.py` include a fresh `httpx.Client` per intent and a 5 ms poll loop; they are
not server-wait measurements. Release-mode book/engine re-pins on current HEAD are in the table
below; older per-hop/durability/storage sections are historical.

**Architecture hardening (2026-12-31).** The 20-finding performance/architecture review was addressed
and rolled to the OrbStack lab as `0.5.0-perfarch1`: 18 findings are fixed, and
the two remaining follow-ups are tracked in [`TODO.md`](./TODO.md) (persistent per-level grid index
under #69e; off-apply projection payload capture under #38b). The pass adds chunked projection
resync, copy-on-write ledger snapshots, incremental engine lookup/cleanup indexes, bounded BFF
book/history reads with SQL keyset pagination, Lease-fenced operator reconciles with bounded probes,
paginated discovery, and incremental terminal chart updates. It adds focused regression tests and
does not publish a new end-to-end capacity claim; findings, evidence and the two follow-ups are in
the [review report](./reports/performance-architecture-review-2026-12-31.md).

**Small footprint.** The complete 12-process spot + perpetual Rust path—two engines, two ledgers,
BFF, market-data service and workers—measured about **153 MiB RSS** in release with market data and
no terminal (about **257 MiB** in the debug demo with both simulators trading). Busy matching and
ingestion processes sampled at 1–2% CPU each. The Vite dev server is a separate ~130 MiB development
process; production serves the built terminal as static files from nginx.

**Perpetual service.** The 100k-direction mass-crash drill accepts 50,000 auction decisions plus
50,000 engine-order ADL decisions in ~0.24–0.29 s (decision p99 ~12–18 µs); the published SLO is
**decision p99 ≤ 50 µs and drain ≤ 2 s** (`PERP_SLO_CHECK=1 cargo bench --bench positions -- --check`).
Fill apply measured p50 ~0.75 µs / p99 ~1.6 µs, and the 10,000-position funding chunk measures ~6 ms.
The 1M-position fixture restores derived indexes and encodes a ~49.6 MiB snapshot; per-user
position/state reads stay in the microsecond range. See
[`perp_ledger/README.md`](./perp_ledger/README.md#verify).

**Options ledger — 1M positions across 128 contracts.** The release-bench matrix shows the
copy-on-write, indexed options ledger stays sub-millisecond on the hot path even at **1,000,000
open positions** (50% long / 50% short, 504,001 accounts, 61.1 MiB snapshot):

| Options-ledger scale (1M positions, 128 contracts) | Result |
|---|---:|
| Snapshot / restore | **213 ms** snapshot (61.1 MiB) with **<1 µs** lock-held `Arc` clone; encode/write off-lock; **0.83 s** restore + index rebuild + validate |
| Full 128-contract risk sweep (1M positions, 500k shorts) | **314 ms** total · **2.45 ms/contract** |
| Placement apply p99 | **3.9 µs** uncontended · **35.7 µs** under 4-reader contention (lock wait p99 **28 µs**) |
| Hot reads p99 | `positions_by_contract(128)` **9.92 µs** · all-contract `contract_risks` **5.75 µs** · `contract_risk` **125 ns** · `user_state_view` **584 ns** |
| Overlapping snapshot COW copy | **88–152 ms** (only an apply that races an in-flight encode pays it) |

The 100k-position fixture is proportionally faster (22.8 ms snapshot, 3.8 µs p99 placement apply,
25.7 ms full risk sweep). Full method, per-read percentiles and live checks are in the
[acceptance table](./docs/options/OPTIONS_LEDGER_ACCEPTANCE.md); `/metrics` exposes
`options_snapshot_*` and `options_apply_cow_*`.

**Ledger-only order entry.** The ledger API coalesces every `Submit` that queued behind the
in-flight write into one `Batch` Raft entry. The BFF commits the durable reservation and returns
`202`; execution (the dispatcher's engine write and bind) is a separate, later step.

| Workload | Result |
|---|---:|
| Durable `PlaceIntent` over gRPC, C=1 / 8 / 32 / 64 / 256 | 61.6 / 1,889 / 5,047 / **8,010** / **16,258** intents/s |
| BFF placements (IOC, in-cluster HTTP), C=1 / 8 / 32 / 64 / 128 | 220 / 844 / 2,795 / 4,244 / **6,752** orders/s |
| BFF placements, C=128 with two BFF replicas | **8,907** orders/s |
| Execution drain, one engine write + one bind per record | ~20–25 orders/s against the lab engine's every-append fsync |

These are OrbStack lab numbers with three voters and every-append fsync, not the Apple M4
reference machine; method and per-concurrency percentiles are in
[`docs/ORDER_SYSTEM_BENCH.md`](./docs/ORDER_SYSTEM_BENCH.md).

**Engine and replicated path.**

| Workload | Result |
|---|---:|
| Order-book deep sweep (100 levels, 2026-12-27 re-pin) | 8.94M fills/s |
| Order-book deep cancels (2026-12-27 re-pin) | 14.87M cancels/s |
| BBO advance / BBO query (2026-12-27 re-pin) | 15.10M advances/s / 387.3M queries/s |
| Realistic mixed replay (add/cancel/amend/stop/iceberg/taker, 2026-12-27 re-pin) | 3.08M ops/s |
| Book occupancy matrix worst case (`static`, 2026-12-27 re-pin) | 3.38M ops/s median (range 3.30–3.58) |
| Replicated writes, 512 in flight (pre-connected, 2026-11-07 cluster) | 114,484 writes/s, p99 5.76 ms |
| Replicated sequential 128-order batches (2026-11-07 cluster) | 227,319 orders/s |
| Local-lease linearizable reads (1 / 64 readers, 2026-11-07 cluster) | 27,357 / 56,924 reads/s; p50 34.8 / 53.5 µs |
| Market-data feed (null sink, historical) | 495k fills/s, 0 drops at an 8,192-frame queue |

Book-only rows are current-HEAD re-pins (2026-12-27, source `f1e2ade` plus uncommitted working
tree) of single-process order-book benchmarks, not end-to-end capacity. The replicated rows are
the dated 2026-11-07 four-node no-fsync cluster measurements (3-of-4 quorum on loopback, all
nodes in one process) and do not model cross-host latency or independent disk contention;
production tuning guidance—including `/write_batch` sizing, fsync modes, write admission and the
recommended profile—is in
[`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md#production-configuration-decisions-2026-11-08).

<a name="security-and-deployment-boundary"></a>
## 🔐 Security and deployment boundary

The HTTP API and the gRPC listener (HTTP port + 1000, Raft, `MatchEngineApi` and events) are
**plaintext and unauthenticated by design**. This is an internal matching platform, not an
internet-facing gateway: run it only on loopback or a trusted private network, firewall both ports,
and terminate TLS plus client authentication at the gateway in front of it. Built-in user-facing
authentication/identity is not included; accounts are keyed by numeric user IDs. TLS/mTLS and
service API authentication are tracked as production gates in [`TODO.md`](./TODO.md) and are
intentionally not implemented in the matching process, where they would add latency without
protecting a public surface.

The node logs a warning when it is bound to a non-loopback address. Request handling is bounded at
the edge before anything reaches Raft: JSON bodies are capped at 1 MiB, `client_order_id` and `/read`
keys have byte/length limits, `/events` pages and waits are bounded, `/write_batch` accepts up to
128 non-nested requests, and gRPC Raft/snapshot messages have fixed limits. Malformed JSON and
invalid fields return `400`; oversized bodies return `413`. See the [engine API
reference](./docs/API.md) for the exact bounds.

## 🔭 Observability UI

One Grafana dashboard covers Raft and market-data rates, scrape health, alerts, operator
reconcile/rollout counters and perp worker health. A `ledger-probe` Deployment also exercises the
BFF's 202 handoff and asserts the ledger's `Σ user + clearing = 0` invariant every 60 s;
`LedgerProbeDown`, `LedgerHandoffProbeFailed`, `LedgerClearingImbalance` and `LedgerProbeStale` alert
on failures. The lab stack is
[`k8s_control_plane/deploy/prometheus/`](./k8s_control_plane/deploy/prometheus) plus the JSON→text
bridge for engine/market-data `/metrics`. Installation, verification and the other views are in
[`docs/OBSERVABILITY.md`](./docs/OBSERVABILITY.md).

![Grafana lab observability dashboard](./docs/grafana-observability.png)

<a name="documentation-and-testing"></a>
## 📚 Documentation and testing

**Services and products**
- [Delivery futures design and V1 status](./docs/delivery/DELIVERY_FUTURES_DESIGN.md) — COIN-M-style inverse quarterly futures: architecture, decisions D1–D16, ledger/state machine, workers, control plane, BFF/API and phased delivery; see the [delivery docs index](./docs/delivery/README.md), [architecture diagram](./docs/delivery-futures.html), [survey](./docs/delivery/DELIVERY_FUTURES_SURVEY.md) and [reuse map](./docs/delivery/DELIVERY_FUTURES_REUSE_MAP.md).
- [Spot service](./ledger/README.md) — accounts/holds, order intents/outbox, dispatcher, ingestor, HA, reconciliation and scaling.
- [Spot documentation](./docs/spot/README.md) — fee deduction, ledger design, recovery matrix and latency.
- [Perpetual service](./perp_ledger/README.md) — ledger, margin/risk, mark, funding, liquidation/ADL, router, bridge, API and commands.
- [Delivery futures ledger and workers](./delivery_ledger/README.md) — inverse ledger, wire v1 / snapshot v1, math, lifecycle, settlement, dispatcher/ingestor/bridge/mark/expiry/liquidator/supervisor binaries and CLI.
- [Perpetual documentation](./docs/perp/README.md) — versioned V1 contract spec, capacity budget, design record, MVP walkthrough, scale audit, industry notes, mark price and liquidation/funding.
- [Options service](./options_ledger/README.md) — ledger, contracts/risk, premium and stress margin, dispatcher/ingestor/bridge, expiry settlement, API and commands.
- [Options documentation](./docs/options/README.md) — survey, feature inventory, design principles, API/UI docs and open decisions.
- [Options ledger acceptance](./docs/options/OPTIONS_LEDGER_ACCEPTANCE.md) — 100k/1M-position scale, snapshot, read/apply, BFF cold-cache and worker-roll evidence.
- [Options system design](./docs/options/OPTIONS_SYSTEM_DESIGN.md) — V1 component architecture, contract-family supervisor, separate ledger, pricing/risk and expiry settlement.
- [Options survey](./docs/options/OPTIONS_SYSTEM_SURVEY.md) — condensed market/feature survey, design principles, reuse map and decisions O1–O12.
- [Grid trading — design and implementation in progress](./docs/grid/GRID_TRADING_IMPLEMENTATION_PLAN.md) — MVP-first plan and current status (ledger/BFF/terminal MVP plus fill hook, admission controls, observer, dedicated `GRID_*` private stream and terminal interaction controls live; control-plane rollout and public API assurance remain); see the [functional spec](./docs/grid/GRID_TRADING_FUNCTIONAL_SPEC.md), [architecture design](./docs/grid/GRID_TRADING_ARCHITECTURE.md) and [decision record](./docs/grid/GRID_TRADING_DECISIONS.md).

**Shared platform**
- [Engine README](./match_engine/README.md) — build/run, configuration and internals.
- [Order desk](./order_system/README.md) — shared spot/perp/options/delivery BFF, wallet, inverse delivery economics, REST subsets and WebSocket surfaces.
- [Market data](./market_data_system/README.md) — Aeron/NATS/JSONL feeds, exchange-style streams, history and `markPrice`.
- [Trading terminal](./trading_terminal/README.md) — shared React/TS desk: spot/perp/delivery/options/grid/wallet, date-qualified delivery contracts, chain-first options UX, Spot Grid workspace and mobile layout.
- [Kubernetes control plane](./k8s_control_plane/README.md) — CRDs (including `DeliveryLedgerService`), operator, rendering/rollouts, manager GUI/API, cells and signed backups.
- [Product API reference](./docs/API_REFERENCE.md) — Spot, Perpetual, Options, Delivery futures and Grid trading BFF REST, shared public market-data WebSocket, unified desk private stream and options listen-key stream.
- [Generated client API docs](https://raymondshe.github.io/docs/api/index.html) · [Rust crate docs](https://raymondshe.github.io/docs/rust/index.html) — trader-facing REST JSON, public/private WebSocket references, generated route catalogue and rustdoc; regenerate into `../docs` with `python3 scripts/generate-rust-docs.py`.
- [Engine API](./docs/API.md) — HTTP application/admin routes, the gRPC Raft service and `MatchEngineApi`.
- [Storage](./docs/STORAGE.md) — WAL, snapshots, recovery and dump tools.
- [Matching](./docs/MATCHING.md) — order types and amendment rules.
- [Match-result delivery](./docs/MATCH_RESULTS.md) — events, cursors and idempotency.
- [Historical bars](./docs/HISTORICAL_BARS.md) — TDengine schema, exact-decimal contract, HA contract and measurements.
- [Testing](./docs/TESTING.md) — cluster suite, replay matrix and failure tests.
- [Performance](./docs/PERFORMANCE.md) — measured baselines, methodology and production tuning.
- [Performance and architecture review (2026-12-31)](./reports/performance-architecture-review-2026-12-31.md) — findings, resolution status, residual follow-ups and OrbStack lab rollout.
- [Placement benchmark](./docs/ORDER_SYSTEM_BENCH.md) — ledger-only order-entry throughput, fsync modes and execution latency.
- [Queue-of-queues batching](./docs/QUEUE_OF_QUEUES.md) — submit coalescer and dispatcher/ingestor batching design.
- [Market-data on Kubernetes](./docs/AERON_K8S_MESSAGE_BUS.md) — message bus, multicast constraints and scale-out profiles.
- [Lab observability](./docs/OBSERVABILITY.md) — metrics-server for HPA CPU, Prometheus bridge, operator metrics, alerts, Grafana dashboard and Loki log shipping.
- [Backup and restore](./docs/RAFT_BACKUP_RESTORE.md) — shared drill contract and per-service state digests.
- [Runbook](./docs/RUNBOOK.md) — cluster, upgrade, migration and recovery procedures.
- [Supply chain](./.github/workflows/security.yml) — SHA-pinned Actions, digest-pinned base images, `scripts/check-pins.py`, RustSec `cargo audit` and SPDX SBOM artifacts.
- [TODO](./TODO.md) — current priorities and roadmap.

```shell
cargo test --manifest-path match_engine/Cargo.toml --locked
cargo test --manifest-path k8s_control_plane/Cargo.toml --locked
cargo test --manifest-path market_data_system/Cargo.toml --locked
cargo test --manifest-path order_system/Cargo.toml --locked
cargo test --manifest-path ledger/Cargo.toml
cargo test --manifest-path perp_ledger/Cargo.toml --locked
cargo test --manifest-path options_ledger/Cargo.toml --locked
cargo test --manifest-path delivery_ledger/Cargo.toml --locked
```

<a name="scope-and-compliance"></a>
## ⚖️ Scope and compliance

Matchengine Raft is intended for lawful research, education, technical discussion, benchmarking and
technology evaluation by licensed institutions. Intended scenarios include broker/dealer and
futures-company order-routing or back-office prototypes, clearing and settlement technology
evaluation by licensed venues and clearing participants, university teaching and reproducible
research, and performance, fault-injection, durability and recovery benchmarking in isolated labs.
It does not provide, market or endorse virtual-currency trading, custody, payment or other
unlicensed financial services. **Use for illegal financial activities is strictly prohibited**,
including unlicensed securities, futures, options, FX, commodity or virtual-currency trading,
fraud, money laundering, terrorist financing, illegal fundraising, gambling, market manipulation,
sanctions evasion or facilitating any criminal offense.

See [`COMPLIANCE.md`](./COMPLIANCE.md), [`USAGE_POLICY.md`](./USAGE_POLICY.md),
[`ETHICS.md`](./ETHICS.md), [`DISCLAIMER`](./DISCLAIMER) and [`SECURITY.md`](./SECURITY.md).

Current reference modules cover spot-style asset ledgers, continuous-forward margin, European
options and dated delivery contracts. They are experimental lab/reference implementations. Some
existing lab manifests use crypto-style symbols as technical fixtures; these are **not**
endorsements or support for virtual-currency trading and are scheduled to be replaced with
neutral/traditional-finance fixtures. The delivery reference ledger
([`delivery_ledger/`](./delivery_ledger/README.md), wire **v1** / snapshot **v1**, `MRDLVSNAP`)
also exists as a technical clearing/ledger example. See
[`docs/delivery/README.md`](./docs/delivery/README.md),
[`docs/delivery/DELIVERY_FUTURES_DESIGN.md`](./docs/delivery/DELIVERY_FUTURES_DESIGN.md) and
[`TODO.md`](./TODO.md) for current design and hardening status.

## 🤝 Contact and credits

- Google Chat: [rshen.sy@gmail.com](https://chat.google.com/u/0/dm/rshen.sy@gmail.com)
- This project is a fork from
  [example-raft-kv](https://github.com/datafuselabs/openraft/tree/main/example-raft-kv) in the
  [OpenRaft](https://github.com/datafuselabs/openraft) project.
- Special thanks to the Databend community and Zhang Yanpo for their support.

## 📄 License

MIT — see [`LICENSE`](./LICENSE).

The project started as a fork of
[example-raft-kv](https://github.com/datafuselabs/openraft/tree/main/example-raft-kv) in the
[OpenRaft](https://github.com/datafuselabs/openraft) project, which is dual-licensed under MIT or
Apache-2.0. The original copyright and license notices continue to apply to code derived from it;
this repository is distributed under the MIT license in `LICENSE`.
