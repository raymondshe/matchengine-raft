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
[![Rust](https://img.shields.io/badge/rust-%E2%89%A5%201.89-orange.svg)](https://www.rust-lang.org)
[![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](./LICENSE)
[![Snapshot v11](https://img.shields.io/badge/snapshot-v11-blue.svg)](./docs)
[![Market-data wire v7](https://img.shields.io/badge/marketdata%20wire-v7-blue.svg)](./docs/MARKET_DATA_PLAN.md)
[![Spot ledger wire v6](https://img.shields.io/badge/spot%20ledger%20wire-v6-blue.svg)](./ledger/README.md)
[![Perp wire/snapshot v8](https://img.shields.io/badge/perp%20wire%2Fsnapshot-v8-blue.svg)](./perp_ledger/README.md)
[![Options wire/snapshot v3](https://img.shields.io/badge/options%20wire%2Fsnapshot-v3-blue.svg)](./options_ledger/README.md)
[![WAL fsync: configurable](https://img.shields.io/badge/WAL%20fsync-configurable-blue.svg)](./docs/STORAGE.md)

**Three exchange services — Spot, Perpetual and Options — on one Raft-replicated matching
platform. The options V1 product surface is complete.**

**Next priority:** the settlement feature is the next priority of this project.

<sub>[中文 README](./README_CN.md)</sub>

Matchengine Raft runs spot, USDT-margined perpetual and European options exchanges on the same
deterministic core. All three services share the matching engine, market-data plane, order-entry
BFF, trading terminal and Kubernetes control plane; each has its own Raft ledger, order lifecycle
and risk model. Every state change is observable: replay the log, dump a snapshot, reproduce a
fill, or watch the book live in the operational console.

**🧭 This page:** ♾️ [Perpetual](#perpetual-service) · 💱 [Spot](#spot-service) · 📈 [Options](#options-service) · 🧱 [Shared foundation](#shared-foundation-for-all-services) ·
🏗️ [Architecture](#architecture) · 🚀 [Quick start](#quick-start) · 🔐 [Security](#security-and-deployment-boundary) ·
📊 [Performance](#performance) · 📚 [Documentation](#documentation-and-testing).

<a name="three-services-one-platform"></a>
## 🌐 Three services, one platform

| | ♾️ **Perpetual service** | 💱 **Spot service** | 📈 **Options service** |
|---|---|---|---|
| **Product** | USDT-margined linear perpetuals, isolated margin v1, mark-price risk | Spot exchange with pre-trade holds, maker/taker fees and asset-aware settlement | European cash-settled single-leg options; one single-symbol engine process per contract, reusing the spot supervisor mode to pack a chain into 3-pod family shards; QQQ/USD reference |
| **Status** | **V1 complete and lab-exercised** — margin/risk, mark, funding, liquidation/ADL, TP/SL, collateral bridge, HA | **Implemented and lab-exercised end to end** — ledger-only entry, holds, fills, fees, 3/5-voter HA, reconciliation and backup drill | **V1 product surface complete and lab-exercised** — ledger/pricer/BFF/control plane/terminal, discovery registration, listing/expiry, live QQQ supervisor chain (146 contracts across four expiries in the quickstart profile) and supervisor-managed risk/expiry workers; the daily expiry/next-date rotation (#56 D0–D4/R0–R4) is complete, including date materialization, readiness/projections, zero-restart pickup, settlement/retirement and bounded retention; the public `/market`/`/public` aliases, the private `/private/stream` user-data WebSocket, and the full option stream surface (`optionMarkPrice`, `!index@arr`, `!optionSymbol`, `optionTicker`, `optionOpenInterest`, Greeks/risk) are implemented (#49c complete); the dynamic target/chain-revision catalog (#54 S3) is live |
| **Core ledger** | [`perp_ledger/`](./perp_ledger/README.md) — separate OpenRaft group, wire **v8**, snapshot **v9** | [`ledger/`](./ledger/README.md) — separate OpenRaft group, wire **v6**, snapshot **v8** | [`options_ledger/`](./options_ledger/README.md) — separate OpenRaft group, wire **v3**, snapshot **v5** |
| **Order path** | `PlacePerpIntent` → `perp-dispatcher` → engine → `perp-ingestor`/D21 router → position | `PlaceIntent` → dispatcher → engine → ingestor → holds/fees | `PlaceOptionIntent` → `options-dispatcher` → engine → `options-ingestor` → position |
| **Risk model** | Isolated margin, leverage tiers, mark price, funding, liquidation/ADL/insurance | Pre-trade freeze, exact fee deduction, no position risk | Stress IM/MM, 5×/8× policy caps, close-only and forced liquidation |
| **Signature features** | Mark-triggered TP/SL, three-reference mark, engine-order ADL + backstop auction, spot↔perp collateral bridge | Coalesced `Submit` batching, `SubmitBatch`, claim/lease outbox, exact 18-decimal accounting | 500-strike windowed chain, chart/book, add-margin bridge, `OptionLedgerService`, contract-family discovery/listing lifecycle; 82-contract reference full-chain supervisor shard (146 in the quickstart); supervisor-managed risk/expiry workers; deterministic daily-chain planner preview with a read-only `/plan` endpoint |
| **Start** | `./scripts/demo-perp-mvp.sh` or `./scripts/demo-local-mvp.sh` | `./scripts/demo-local-mvp.sh` or `./scripts/demo-pair.sh` | `kubectl apply -f k8s_control_plane/deploy/options-qqq.yaml`; `./scripts/options-orbstack-smoke.sh` |

**Liquidity:** [liquidity-rs](https://github.com/raymondshe/liquidity-rs) is the liquidity solution
for the exchange, covering the spot, perpetual and options markets.

The **Perpetual service is the primary product path**, and the **options V1 product surface is
complete** on the same engine, market-data and control-plane foundation, with a separate options
ledger. The options ledger is
[`options_ledger/`](./options_ledger/README.md), with the off-ledger
[`options-pricer`](./options_ledger/README.md) publishing marks/IV/Greeks and the replicated
stress checkpoint. The options stack includes dynamic market-data discovery, the options BFF and
Binance-compatible REST surface, the expiry/risk-close workers, the options CRDs plus the
`OptionLedgerService` control-plane renderer/API/GUI, the family discovery/ready gate and
listing/expiry lifecycle, the packed supervisor family shard and risk/expiry worker supervisors
(82-contract QQQ reference in one 3-pod shard; the quickstart runs 146 contracts across four
expiries; one worker pod), and the chain-first terminal with a windowed
500-strike chain, chart/book tab, WebSocket book/tape, add-margin flow and phone sheet. The expiry
supervisor caches each contract's replicated spec for 30 s and stops polling once the contract is
settled, so its idle per-contract cadence does not become one ledger read per tick. The daily expiry/next-date rotation (#56) is complete and
lab-verified: **R0** removes closed execution state; **D0/D1a** add the additive
`spec.listing`/`status.chain` schema, the pure planner and the `/plan` preview, and materialize a
date's expiry/series/symbol/deployment/route CRs with the `openTs` gate; **D1b** publishes the
readiness chain (`ListingPartial`/`ChainReady`) and renders the pricer projection; **D2**
hot-reloads the ledger bootstrap, dispatcher/ingestor target file and BFF targets so a new date
needs no rollout; **D3** projects settlement from the ledger, accepts market-data/kline closing
sources and retires settled dates after retention; **R1–R4** bound the ledger's terminal state,
ignore stale marks, archive before prune and guard the reduce-only fill race. D4 is verified on the
OrbStack quickstart: 40 contracts/11 expiries, `ChainReady`, and no pod restarts across a
`liveExpiries` 2→10 rotation. The checked-in quickstart profile now materializes three daily dates
with 21 strikes centered on the live QQQ index (42 contracts per date) in one supervisor shard per
date; with the 20 static contracts that is 146 contracts/4 expiries. The private/public
WebSocket surface (#49c) is in
[`OPTIONS_WEBSOCKETS.md`](./docs/options/OPTIONS_WEBSOCKETS.md): the ledger `StreamUserEvents`/
`GetUserOverview` feed, a NATS JetStream KV 60-minute listen-key store with a process-local
fallback, a BFF fan-out hub and market-data `/market`/`/public` aliases, with no new
pod or CRD. The spot service is the balance-owning foundation and the
reference implementation of ledger-only order entry. See the
[options system design](./docs/options/OPTIONS_SYSTEM_DESIGN.md) for the component architecture and
V1 design, and the [options survey](./docs/options/OPTIONS_SYSTEM_SURVEY.md) for the condensed
market/feature survey summary and decisions O1–O12.

<a name="options-service"></a>
### 📈 Options — ledger, pricing, control plane and terminal

Options V1 sits alongside the perpetual service. The ledger lives in
[`options_ledger/`](./options_ledger/README.md) as a separate OpenRaft group with its own wire and
snapshot version, and supports the [design's](./docs/options/OPTIONS_SYSTEM_DESIGN.md) first shape:
European, cash-settled, single-leg contracts on one liquid ETF/fiat underlying, using QQQ/USD as
the reference example and settling in its quote asset (USD), with one unchanged engine/Raft group
per contract. The off-ledger
[`options-pricer`](./options_ledger/README.md) computes Black-Scholes marks, bid/ask IV,
Greeks and the QQQ/USD stress checkpoint, publishes a NATS mark/IV/Greeks view and serves the
bounded `/v1/chain`/`/v1/surface` read model. The options BFF adds a ledger-only options
target to [`order_system/`](./order_system/README.md), native `/options/v1` account/position/margin/
chain/order reads and a signed `/eapi/v1` Binance-compatible REST subset. The cross-product
browser/partner REST and WebSocket map is the
[Product API reference](./docs/API_REFERENCE.md#5-options-bff). `options-expiry` and
`options-risk` drive close-only/expiry settlement and the health-triggered forced close with
the insurance/shortfall waterfall; both can run under one `options-worker-supervisor` pod per
component with one child per contract. Each expiry child caches the replicated contract spec for
30 s (invalidated on every status write) and returns immediately once the contract is settled, so a
large chain does not generate one ledger read per contract per poll. Each new
contract engine registers with the market-data service, which adds its feed, WebSocket streams and
TDengine history without a restart. Option writers post stress-based margin and lever short
positions up to the policy caps (5× standard / 8× market maker); long options are paid in full and
premium is never the margin base. The market-data service serves each discovered contract's
streams. The terminal is chain-first: expiry/strike filters, a windowed 500-strike
two-sided call/put chain, a contract/underlying chart, a WebSocket book/tape with BFF fallback, a
margin/leverage ticket, add-margin/collateral flow, positions/orders/exercise history and a phone
bottom sheet. The selected contract rides the shared terminal `/md/ws` and the account/order feed
uses the options `/private/stream`; only the live browser tab holds those sockets. The #57
performance/scale pass landed copy-on-write option snapshots, derived per-contract open-interest
counters, indexed history pages and follower-preferred postcard reads; the 1M-position acceptance
rerun remains. The `OptionLedgerService` control-plane cell renders the ledger, workers, discovery
registration and listing lifecycle. Pricing, IV/Greeks and marks stay off-ledger; expiry,
auto-exercise and cash settlement are deterministic ledger operations. Daily dates are materialized
as `<target>-<YYMMDD>` supervisor shards (`quick-options-261225` for the static 12-25 chain
plus `quick-options-<YYMMDD>` for generated dates); `placement.templateShard`
separates the clone template from the generated prefix, and `SymbolShard.spec.workloadName` pins a
previous Kubernetes workload so a catalog rename adopts the existing StatefulSet, Services and PVCs
instead of recreating per-contract engine state. After a date is delisted and its retention window
elapses, the operator removes its symbol/series/expiry/deployment CRs and its date shard; a retired
template is paused. The public options
`/market`/`/public` aliases and the private `/private/stream` user-data WS are implemented, along
with `optionMarkPrice`/`!index@arr`/`!optionSymbol`/`optionTicker`/`optionOpenInterest` and the
private `GREEK_UPDATE`/`RISK_LEVEL_CHANGE` events (#49c complete). Combos/RFQ, American exercise, physical delivery and portfolio
margin are deliberately later phases.

[Options ledger →](./options_ledger/README.md) ·
[Architecture and V1 design →](./docs/options/OPTIONS_SYSTEM_DESIGN.md) ·
[Live-contract billboard (read model) →](./docs/CONTRACT_BILLBOARD.md) ·
[Trading UI →](./docs/options/OPTIONS_TRADING_UI.md) ·
[Binance-compatible API →](./docs/options/OPTIONS_BINANCE_API.md) ·
[Margin and writing leverage →](./docs/options/OPTIONS_MARGIN_AND_LEVERAGE.md) ·
[Options survey summary and decisions O1–O12 →](./docs/options/OPTIONS_SYSTEM_SURVEY.md)

#### Options components

| Component | Role |
|---|---|
| [`options_ledger/`](./options_ledger/README.md) | Raft ledger: contracts, USD collateral/holds, signed positions, risk policy/checkpoint/mark, premium/IM reservation, intents/outbox and expiry settlement |
| `options-dispatcher` | Sole engine writer: claims outbox records under a replicated lease, groups by target and coalesces one engine `Batch` per page |
| `options-ingestor` | Ordered fill/lifecycle ingestor (`ApplyOptionEvents`), one loop per target in `--ingest` mode |
| `options-bridge` | Spot escrow ↔ options collateral worker: deposit/withdraw, reconciliation, stuck-transfer reporting and the `bridge_not_backed` gate |
| `options-cli` | Contract/account/position/risk/settlement admin, membership, stats, state digest and pending-outbox reads |
| `options-worker-supervisor` | One pod per risk/expiry component runs one child per contract from a rendered `workers.json`; starts/stops/replaces children on config change, restarts failures with bounded backoff and serves `/health`, `/ready`, `/processes` |
| [`trading_terminal/`](./trading_terminal/README.md) | Chain-first options page: windowed chain, contract/underlying chart, live book/tape, margin ticket, add-margin flow and mobile sheet |
| [`k8s_control_plane/`](./k8s_control_plane/README.md) | `OptionLedgerService` cell, contract-family/discovery gate, listing/expiry status and option backup |
| Contract-family supervisor | Live for the QQQ chain: reuses the existing `supervisor` mode with one 3-pod shard per underlying/capacity bucket, one single-symbol engine child per contract per pod, and `processes.json` add/remove for daily expiry rotation; dedicated shards stay available for hot/single contracts; the dynamic target catalog (S3) is live ([grouping note](./docs/options/OPTIONS_ENGINE_GROUPING.md)). |

![Live QQQ/USD options terminal](./docs/options/trading-terminal-options.png)

*Live QQQ/USD options terminal on the OrbStack quickstart: the nearest generated expiry shows 21 strikes centered on the live index, the 146-contract target set (three daily chains plus the static 12-25 chain), the chain/book switch, mark/Greeks strip and the ledger-backed ticket.*

The production QQQ reference cell lists the full **82-contract** `qqq-261225` chain (strikes 400–800 in 10-point steps, calls and puts) in one 3-pod supervisor shard with one engine child per contract per pod. Risk/expiry and the dispatcher/ingestor/bridge run as batched children of one combined `options-worker-supervisor` pod (one expiry child with per-contract terms, one risk child, and 3 singletons), so a new strike only updates the rendered ConfigMap and replaces the affected child. Each contract keeps the spec cached for 30 s and a settled contract short-circuits, so the steady-state poll is a local timer check rather than a ledger read. The screenshot above is the quickstart lab: 21 strikes per daily expiry and 146 contracts across four expiries. The 500-strike `?optionsStress=500` fixture remains a dev-only rendering/performance view.

<a name="perpetual-service"></a>
## ♾️ Perpetual service

The perpetual service is a complete isolated-margin perpetual exchange. It owns
collateral, positions and risk in a **separate Raft group** from spot, so perp traffic, snapshots,
wire upgrades and failures do not touch spot balances. USDT moves between the two ledgers only
through an idempotent, crash-resumable collateral bridge.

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
engine write and binds the sequence; the ingestor applies fills in engine log order. A fill moves the
order hold into position margin, updates the price-weighted entry and realized PnL, and releases
margin proportionally on a partial close (a full close releases the entire margin claim — the v13
fix). A reduce-only order cannot flip the position, and sibling reduce-only volume is reserved
through a derived `(user, instrument, side)` index.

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

- **Mark (`perp-mark`).** Aggregates live Binance, OKX, Bybit and Gate.io quotes (or a normalized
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

### Run the perpetual service

```sh
# Perp-only V1 stack: spot ledger + perp ledger + engine + dispatcher + ingestor +
# bridge + demo BFF, with a seeded BTC/USDT instrument.
./scripts/demo-perp-mvp.sh
MVP_SMOKE=1 ./scripts/demo-perp-mvp.sh   # full self-test, then exit

# Spot + perpetual on one bare-metal host, with the React terminal.
./scripts/demo-local-mvp.sh --terminal
./scripts/demo-local-mvp.sh --smoke
```

The Mark price worker listens on `127.0.0.1:27700`; the funding and liquidator workers run beside
it and the BFF target carries `perpMarkAddr`. See [`docs/perp/PERPETUAL_MVP.md`](./docs/perp/PERPETUAL_MVP.md)
for the walkthrough and [`docs/RUNBOOK.md`](./docs/RUNBOOK.md#bare-metal-single-node-demo-no-orbstack)
for ports and the resource profile.

To exercise a live book without clicking, keep the stack running and start the perpetual simulator:

```sh
python3 scripts/perp-sim.py --bff http://127.0.0.1:24900 \
  --mark-url http://127.0.0.1:24980/ready
```

It keeps a two-sided maker ladder around the live mark and sends market orders from a taker user,
topping up perp collateral from spot through the BFF when free USDT is low.

![Perpetual trading terminal with mark/index strip, positions and collateral wallet](./docs/perp/trading-terminal-perp.png)

*The shared terminal in Perpetual mode: mark/index strip, funding countdown, margin/risk cards,
positions with ROE and a reduce-only close, TP/SL editor and conditional-orders tab.*

### Perpetual API surface

The browser/partner-facing BFF REST and public WebSocket contract is in the
[Product API reference](./docs/API_REFERENCE.md#4-perpetual-bff). The internal API is the gRPC
`LedgerApi` (protobuf envelope, versioned postcard payloads).
`GetUserState` returns one coherent per-user view (account, positions, conditionals, transfers, mark
and risk) for the BFF's 1 Hz poll. The JSON `Read` surface covers `stats`, `instrument`, `position(s)`,
`risk`, `instrument_risk`, `liquidations`, `funding`, `funding_sweep`, `insurance`, `conditional`,
`decision`, `triggerable`, `target`, `bindings`, `posting`, `bridge`, bridge liability/backing,
`outbox` and lease stats. See [`perp_ledger/README.md`](./perp_ledger/README.md) for the full key
list and command reference.

### Perpetual evidence

- Tests: `perp_ha` (three-voter leader kill; reads, writes, `ClaimOutbox` and `SubmitBatch` continue),
  `perp_router_ha` (cross-cell fills through a taker-cell leader kill), `perp_pipeline` (full
  dispatcher→engine→ingestor position path), `perp_router` (two-cell split, idempotency, close-only),
  `target_scale` (1,000 targets), `perp_bridge` (escrow round trip and crash recovery).
- Evidence: 1M-position bench (`cargo bench --bench positions`), 100k-direction mass-crash drill with
  a published **p99 ≤ 50 µs and drain ≤ 2 s** SLO (`PERP_SLO_CHECK=1 ... -- --check`), and the live
  three-voter spot and perp matrices.
- Lab deployment: three perp-ledger voters with `walSync: true`, a three-voter perp engine shard,
  graceful leader kill/rejoin, cross-cell router failover, the V1 wallet/positions/conditional UI,
  the collateral bridge and the perp status/metrics/probe/SIGTERM operations path.

Design record: [`docs/perp/PERPETUAL_DESIGN.md`](./docs/perp/PERPETUAL_DESIGN.md) (current contract: [`perp_ledger/README.md`](./perp_ledger/README.md)) ·
[scale audit](./docs/perp/PERPETUAL_SCALE_AUDIT.md) ·
[industry notes](./docs/perp/PERPETUAL_INDUSTRY_NOTES.md) ·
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

### Run the spot service

```sh
./scripts/demo-local-mvp.sh --terminal   # spot + perp stack, terminal at :24900
./scripts/demo-pair.sh                   # two engines + order desk
./scripts/test-cluster.sh                # four-node engine cluster and membership drill
```

See [`ledger/README.md`](./ledger/README.md) for the node, dispatcher and ingestor commands, and
[`docs/spot/IN_MEMORY_ASSET_MANAGEMENT.md`](./docs/spot/IN_MEMORY_ASSET_MANAGEMENT.md) for the condensed design decisions (current contract: [`ledger/README.md`](./ledger/README.md)).

![Spot trading terminal with order book, trade tape and live candles](./docs/spot/trading-terminal-spot.png)

*The shared terminal in Spot mode: market-data-fed ladder, trade tape, history-seeded chart and the
ledger-backed wallet.*

### Spot evidence

- Tests: ledger intent/outbox/settlement, three-voter leader kill, dispatcher crash recovery,
  reconcile mismatch classes, follower redirects, backup/restore digest equality, engine cluster
  recovery and replay.
- Lab deployment: six ledger-enforced symbols, 3-voter `ledger-ha`, per-target Lease + HPA,
  follower reads, the HTTP-write guard/leader-kill/ingestor-restart matrix and the
  `ledger-cli reconcile` clean check.

<a name="shared-foundation-for-all-services"></a>
## 🧱 Shared foundation for all services

Everything below is shared by the spot, perpetual and options services. The services differ in their ledger,
order intent type and risk model, not in the matching/market-data/operations foundation.

| Component | What it provides | Used by | README |
|---|---|---|---|
| [`match_engine/`](./match_engine/README.md) | Deterministic price-time book, full order-type lifecycle, exact 18-decimal arithmetic, Raft/WAL/snapshots, replicated events and the market-data tap | All three — one engine group per symbol per service | [Engine](./match_engine/README.md) |
| [`market_data_system/`](./market_data_system/README.md) | Aeron/NATS/JSONL consumer, Binance-style WebSocket streams, TDengine historical bars and the public `markPrice` stream | All three — spot and option book/trades, perp mark/index | [Market data](./market_data_system/README.md) |
| [`order_system/`](./order_system/README.md) | Stateless order-entry BFF/WebUI with spot, perp and options targets, wallet bridge, positions and borrowed Binance-style `/api/v3` + signed `/eapi/v1` REST subsets | All three | [Order desk](./order_system/README.md) |
| [`trading_terminal/`](./trading_terminal/README.md) | React/TS Binance-style terminal with Spots/Perpetuals/Options/Wallet pages, one public plus one private socket, chain-first options page, chart, positions and conditional orders | All three | [Terminal](./trading_terminal/README.md) |
| [`liquidity-rs`](https://github.com/raymondshe/liquidity-rs) | Liquidity solution for the spot, perpetual and options markets | All three | [Liquidity](https://github.com/raymondshe/liquidity-rs#readme) |
| [`k8s_control_plane/`](./k8s_control_plane/README.md) | CRDs, Lease-elected operator, rendering/rollouts, `LedgerService`, `PerpLedgerService`, `OptionLedgerService`, market data, order systems, terminal and signed backups | All three | [Control plane](./k8s_control_plane/README.md) |
| [`match_engine::store`](./docs/STORAGE.md) | Segmented WAL, atomic snapshots, recovery and the portable backup/verify/restore bundle with service state digests | Engine and all three ledger services | [Storage](./docs/STORAGE.md) · [Backup drill](./docs/RAFT_BACKUP_RESTORE.md) |
| [`shared/service/`](./shared/service/) | `matchengine-service`: Kubernetes `Lease` client/manager, SIGTERM/Ctrl-C drain, `now_ms` and the Origin/action-header guard | Engine, all three ledgers, order desk and market-data service | [Shared components](./docs/SHARED_COMPONENTS.md) |
| [`shared/ledger-kit/`](./shared/ledger-kit/) | `matchengine-ledger-kit`: versioned wire framing, generic Raft gRPC transport (unchanged per-product proto packages), submit coalescer, redirect/bootstrap helpers and collateral-bridge state machine | All three ledger crates | [Shared components](./docs/SHARED_COMPONENTS.md) |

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
- **Binance-style WebSocket:** `<symbol>@bookTicker`, `@trade`, `@depth`, `@kline_*`, `@markPrice`
  and status streams; live `UNSUBSCRIBE`/`SUBSCRIBE`, conflation, connection/subscription/byte
  budgets and a 4,096-client fan-out run.
- **TDengine history:** sparse traded `1s` bars plus `1m`/`5m` rollups, read-time `INTERVAL` for
  coarser bars, exact decimal text end to end, per-symbol writer Leases, REST tail repair and
  `/klines` / `/bars` / WS replay. See [`docs/HISTORICAL_BARS.md`](./docs/HISTORICAL_BARS.md).

### Order entry and terminal

The BFF is stateless and serves every user: a target list describes each engine/symbol, with optional
`ledgerAddr` (spot) or `perpLedgerAddr`/`perpInstrument`/`perpTarget` (perpetual). Spot targets use
ledger-only entry by default; perp targets reserve margin through `PlacePerpIntent`. A one-second
target cache protects the engine from per-client polling, while the terminal reads the book and tape
from the market-data WebSocket. The React terminal is one SPA with **Spots / Perpetuals / Options /
Wallet** pages: a Binance-style book, chart, ticket, wallet transfers, a Positions/conditional-orders
view and the chain-first options workspace. Order entry goes through the BFF; the browser never
calls engine `/write`.

The terminal keeps one public `/md/ws` (or the optional `/mdopt/ws` options-cell fallback) plus
one private socket at a time: the desk
`/demo/api/private/stream` multiplexes balances and match events, the options page uses the
listen-key `/private/stream`, and the wallet uses `/demo/api/private/assets` when the desk stream is
not mounted for its target. A 2 s `LiveTabProvider` lease elects one visible/interacted browser
tab; background tabs release the feeds, and a stale claim is taken over after 6 s. The browser
exposes `data-live-tab` and `data-private-sockets` for diagnostics.

### Kubernetes control plane

- Seventeen `matching.io/v1` CRDs: sixteen control-plane kinds — fifteen desired-state kinds
  including `LedgerService`, `PerpLedgerService`, the options catalog (`OptionUnderlying`,
  `OptionExpiry`, `OptionSeries`, `OptionsRiskPolicy`, `OptionLedgerService`),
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
  with optional ingestor/dispatcher workers and per-target Lease/HPA.
- Read-only spot, perpetual and options ledger consoles are served by each ledger's status
  listener and linked from the manager via `spec.consoleHost`; only the spot console keeps the
  guarded admin actions.
- Signed backup/drill bundles, a manager GUI, the observability stack (metrics-server, Prometheus
  bridge, Grafana, Loki) and the reference acceptance matrix are in place.
- Per-expiry options shards are named `<target>-<YYMMDD>` and may pin
  `spec.workloadName`, so a catalog rename such as `quick-options` → `quick-options-261225`
  keeps the live StatefulSet, Services and PVCs and does not reset per-contract engine state;
  expired dates are retired with their symbols and date shard after the ledger reports `Delisted`
  and the retention window elapses.
- The manager maps internal lowercase CR/engine names to canonical display labels through
  `symbolLabels` on `/api/v1/catalog`: spot `GBP-USD`, perpetual `BTC-USDT-PERP`, and options
  `QQQ-261225-500-C` (`BASE-YYMMDD-STRIKE-C|P`).
- Every manager request carries an `X-Request-ID`: it is accepted or generated at the edge, echoed
  on the response, logged with method/path/status/latency, stored on audit rows (and in error
  bodies), and forwarded through the engine/ledger console proxies.

![Kubernetes control plane manager GUI](./docs/kubernetes-control-plane.png)

*The manager GUI: shard catalog, placement/validation, per-shard release/capacity gates, backup
status, upgrades and engine-console links, alongside market-data, order-system, spots, perpetual,
options and terminal views.*

<a name="architecture"></a>
## 🏗️ Architecture

This project extends the
[example-raft-kv](https://github.com/datafuselabs/openraft/tree/main/example-raft-kv) with persistent
storage, a gRPC transport and a live market-data path. Each service is a set of independent Raft
groups: one group per spot symbol engine, one per perpetual symbol engine, one per option contract
engine, one spot ledger group, one perp ledger group and one options ledger group per underlying
(plus per-cell groups when the D21 router is sharded).

<p align="center"><strong>🏗️ Spot and perpetual architecture</strong></p>

<p align="center">
  <a href="./docs/matchengine-raft-spot-perp.html"><img src="./docs/matchengine-raft-spot-perp.png" alt="matchengine-raft spot and perpetual platform: shared order BFF, separate spot and perp Raft ledgers and engines, NATS market-data bus, market-data service and TDengine, and the Kubernetes control plane" width="1000"></a>
</p>

<p align="center"><em>Spot and perpetual run separate Raft ledgers and symbol engines; the outbox dispatcher is the sole engine writer, and NATS carries engine and mark frames to the market-data plane. 🖼️ <a href="./docs/matchengine-raft-spot-perp.html">Open the interactive diagram</a>.</em></p>

<p align="center"><strong>📈 Options architecture</strong></p>

<p align="center">
  <a href="./docs/options/options-system-architecture.html"><img src="./docs/options/options-system-architecture.svg" alt="Options architecture: chain-first terminal and BFF, an options ledger per underlying, dispatcher and ingestor, one 3-voter engine per contract in a packed supervisor family shard, off-ledger pricer and risk, supervisor-managed expiry/risk workers, market-data discovery and the Kubernetes control plane" width="1000"></a>
</p>

<p align="center"><em>Options reuses the same pattern: one unchanged 3-voter engine group per contract packed into a 3-pod supervisor family shard, a separate options ledger per underlying, and one dispatcher/ingestor pair. Pricing, mark and IV stay off-ledger; risk/expiry and the dispatcher/ingestor/bridge run under one combined worker-supervisor pod per cell. 🖼️ <a href="./docs/options/options-system-architecture.html">Open the interactive diagram</a> · <a href="./docs/options/OPTIONS_SYSTEM_DESIGN.md">Options design</a>.</em></p>

<p align="center"><strong>⚙️ Runtime architecture</strong></p>

<p align="center">
  <a href="./docs/matchengine-raft-runtime.html"><img src="./docs/matchengine-raft-runtime.png" alt="Three-voter match engine runtime with order-desk and market-data tiers" width="1000"></a>
</p>

<p align="center"><em>Three-voter engine cluster, order-desk tier shared by user ID, and the leader-gated feed fanned out to stateless market-data instances.</em></p>

Peer-to-peer Raft RPCs, the trusted-service `MatchEngineApi`, and the `EventService` stream use gRPC
on `port + 1000`; the public application/management JSON API stays on `--http-addr`. The spot, perp
and options ledgers each expose their own gRPC API and wire/snapshot version. The BFF and clearing
workers use gRPC; `MATCHENGINE_HTTP_WRITES=0` closes the JSON order-write routes once clients have
migrated.

**Runtime notes.** `RAFT_CORE_WORKERS` moves RaftCore and the state-machine worker onto a dedicated
runtime; leader-consistent reads default to `local_lease` with a `ReadIndex` fallback while `/read`
stays local; and market-data egress uses a bounded `try_send` off the consensus path, so a slow
subscriber never blocks `apply`. On the spot path, the BFF commits a `PlaceIntent` and returns `202`
as soon as the reservation is durable; on the perp path it commits a `PlacePerpIntent` with margin
reserved. The ledger APIs coalesce concurrent submits, and the outbox dispatcher (replicated
claim/lease) is the only engine writer.

<a name="quick-start"></a>
## 🚀 Quick start

The fastest way to see the whole system is the laptop demo: one script starts the ledgers, engines,
BFF, market data and terminal, and the simulators keep both books moving.

| Goal | Start here |
|---|---|
| **⭐ Try perpetual trading** | [`docs/perp/PERPETUAL_MVP.md`](./docs/perp/PERPETUAL_MVP.md) or `./scripts/demo-perp-mvp.sh` |
| **⭐ Try spot + perpetual with the terminal** | [`docs/RUNBOOK.md`](./docs/RUNBOOK.md#bare-metal-single-node-demo-no-orbstack) or `./scripts/demo-local-mvp.sh --terminal` |
| **⭐ Try spot, perpetual and options on OrbStack** | [Minimal OrbStack lab](#quickstart-orbstack) or `./scripts/quickstart-orbstack.sh` |
| Inspect a single engine and its HTTP API | [Run the engine](#run-the-engine) below |
| Exercise replication, membership and recovery | [Start a local cluster](#start-a-local-cluster) below |
| Run the spot ledger and its Raft tests | [`ledger/README.md`](./ledger/README.md) |
| Run the perp ledger, dispatcher, ingestor and workers | [`perp_ledger/README.md`](./perp_ledger/README.md) |
| Operate a multi-symbol fleet | [`k8s_control_plane/README.md`](./k8s_control_plane/README.md) |
| Understand the design before running anything | [Architecture](#architecture) and [Documentation](#documentation-and-testing) |

<a name="quickstart-orbstack"></a>
### Minimal OrbStack lab: spot + perpetual + options

`./scripts/quickstart-orbstack.sh` deploys one small stack into the `match-quickstart` namespace:

- one spot market (GBP/USD), one perpetual (BTC/USDT) and a 20-contract static QQQ chain
  (10 calls + 10 puts, strikes 600-690), plus the daily dates the control plane materializes from
  `spec.listing`;
- one-voter spot, perpetual and options ledgers, with three small voters per engine shard;
- one NATS-fed market-data service, one order BFF and one terminal, published on loopback ports
  8080/8099/18081 by the ingress-nginx controller plus a managed Docker front door;
- a live external perp mark (Binance + Bybit + Gate) and QQQ/USD index (Yahoo with a CNBC fallback)
  plus perp funding/liquidation workers;
- a single-node TDengine history store so the terminal can load historical bars;
- the manager and operator console, scoped to that namespace.

The 20-contract static ladder is 600-690, centred on the live QQQ index around 650.
The full lab uses the wider 400-800 ladder. The quickstart `OptionLedgerService` enables
`spec.listing`, so the operator materializes the next daily dates with 21 strikes centered on the
live QQQ index into one supervisor shard per date; the checked-in profile starts with three dates
(42 contracts each, plus the 20 static contracts = 146 contracts/4 expiries) under a 64-child cap.
The manager previews the plan without writing anything:

```shell
curl -s 'http://127.0.0.1:8099/api/v1/option-ledger-services/quick-options-ledger/plan?anchor=630.35' | jq
```

The preview is read-only and resolves dates, strikes and deterministic contract ids. Materialization
and the zero-restart projections are live; `capacity_exceeded`/`slot_conflict` are reported only
when a plan no longer fits the shard. `./scripts/options-daily-rotation.sh live` adds a date and
proves zero pod restarts.

It needs OrbStack with Kubernetes and roughly 4 GiB of scheduled memory (8 GiB free recommended).
Build the eight local images once, or after a source change, then start the stack. The script
preloads the digest-pinned base images and builds every target in one `docker buildx bake --load`
solve from `docker/orbstack.Dockerfile`; one shared Rust builder stage with BuildKit cache mounts
compiles all Linux binaries once and the remaining targets only add their small runtime layers:

```shell
./scripts/publish-images.sh --build
./scripts/quickstart-orbstack.sh
```

**Open in your browser:**
- **Terminal:** **[http://127.0.0.1:8080](http://127.0.0.1:8080)**
- **Control plane:** **[http://127.0.0.1:8099](http://127.0.0.1:8099)**
- **Order BFF:** **[http://127.0.0.1:18081](http://127.0.0.1:18081)** (demo UI at `/demo/`)

The script installs the shared `ingress-nginx` controller if needed and starts the detached
`match-quickstart-frontdoor` Docker container (`--restart unless-stopped`) on loopback ports 8080,
8099 and 18081. The three Ingress hosts are in
`k8s_control_plane/deploy/quickstart/ingress.yaml`; the front door rewrites `Host` and `Origin` per
listener so same-origin browser mutations pass the manager and order-system guards. No
port-forward shell stays open. `status` reports the front door, `down` removes it, and
`--no-forward` (alias `--no-ingress`) deploys without starting it.

The spot, perpetual and options ledger tabs link every service to its embedded **Web UI**
through the manager proxy, so no extra port-forward is needed.

Users 0-9 are funded on the spot ledger; use the terminal **Wallet** to bridge USDT to perpetual
and USD to options. The option chain shows 10 calls and 10 puts across strikes 600-690, with
marks, IV, Greeks and stress margin.

`./scripts/quickstart-orbstack.sh status` shows the pods and CR phases; `down` deletes the namespace
and demo data while keeping the shared CRDs and built images. The single-node TDengine stores
historical bars; there is no Prometheus/Grafana/Loki stack. This is a first-look lab, not a
durable production cell.

### Run the engine

```shell
cd match_engine
cargo build --release
cargo run --release --bin matchengine-raft -- --id 1 --http-addr 127.0.0.1:21001
```

`protoc` is not required: the build script vendors it. Rust 1.89 or later is required (edition 2024).

### Start a local cluster

```shell
./scripts/test-cluster.sh
```

The script builds, starts a four-node cluster, initialises it, adds learners, changes membership
and reads the book back from every node. Use `--nodes N`, `--base-port`, `--keep`, `--no-fsync`,
`status` and `stop` to control it. See the [runbook](./docs/RUNBOOK.md) for manual startup,
membership changes, failure drills and recovery.

### Run the demos

```shell
./scripts/demo-perp-mvp.sh               # perp V1: spot ledger + perp ledger + engine + workers + BFF
./scripts/demo-local-mvp.sh --terminal   # spot + perp + market data + terminal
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

See [the simulator and resource-footprint guide](docs/RUNBOOK.md#spot-perpetual-and-options-simulators) for
the ladder, position and `ps`/`top` options.

<a name="security-and-deployment-boundary"></a>
## 🔐 Security and deployment boundary

The HTTP API and the gRPC listener (HTTP port + 1000, Raft, `MatchEngineApi` and events) are
**plaintext and unauthenticated by design**. This is an internal matching platform, not an
internet-facing gateway: run it only on loopback or a trusted private network, firewall both ports,
and terminate TLS plus client authentication at the gateway in front of it. TLS/mTLS and API
authentication are tracked as the P0 production gate in [`TODO.md`](./TODO.md) and are intentionally
not implemented in the matching process, where they would add latency without protecting a public
surface.

The node logs a warning when it is bound to a non-loopback address. Request handling is bounded at
the edge, before Raft proposes anything:

| Surface | Limit |
|---|---|
| Application/management JSON bodies | 1 MiB (`MAX_REQUEST_BODY_BYTES`) |
| `client_order_id` | 1–128 bytes, ASCII letters/digits plus `. _ - :`; empty rejected |
| `/read` key | 1–128 printable ASCII bytes |
| `/events` page size | 1–1000 events |
| `/events` long-poll wait | 0–1000 ms (`wait_ms`) |
| `/write_batch` | 1–128 non-nested requests, unique `client_order_id`s |
| gRPC Raft message | 64 MiB (`MAX_MESSAGE_SIZE`) |
| gRPC snapshot stream | 256 MiB total (`MAX_SNAPSHOT_BYTES`), checked before each chunk is staged |

Malformed JSON and invalid fields return `400`; oversized bodies return `413`. The replicated
`client_order_id` dedupe map retains at most 262,144 records, so the key bound also bounds its
memory.

<a name="performance"></a>
## 📊 Performance

Headline numbers from the reference machine (Apple M4, Rust 1.93.1, release bench profile). Book-only
rows exclude HTTP, Raft and WAL; replicated rows use four in-process loopback voters with WAL fsync
disabled. Methodology, percentiles, durability modes and caveats are in
[`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md).

**Laptop footprint.** The complete 12-process spot+perp Rust path — two engines, two ledgers, BFF,
market-data service and workers — measured about **257 MiB RSS** in the debug demo with both
simulators trading, and about **153 MiB** in release with market data and no terminal. `top`
sampled the busy matching and ingestion processes at 1–2% CPU each. The Vite dev server is a
separate ~130 MiB development process; production serves the built terminal as static files from
nginx. Reproduce the snapshot with `ps`/`top` in the
[bare-metal runbook](./docs/RUNBOOK.md#resource-footprint-on-a-laptop).

**Perpetual service.** The 100k-direction mass-crash drill accepts 50,000 auction decisions plus
50,000 engine-order ADL decisions in ~0.24–0.29 s (decision p99 ~12–18 µs); the published SLO is
**decision p99 ≤ 50 µs and drain ≤ 2 s** (`PERP_SLO_CHECK=1 cargo bench --bench positions -- --check`).
Fill apply measured p50 ~0.75 µs / p99 ~1.6 µs on the development host, and the 10,000-position
funding chunk measures ~6 ms. The 1M-position fixture restores derived indexes and encodes a
~49.6 MiB snapshot; per-user position/state reads stay in the microsecond range. See
[`perp_ledger/README.md`](./perp_ledger/README.md#verify).

**Options ledger.** State is copy-on-write (`Arc<OptionState>`), so a snapshot takes an O(1) clone
under the lock and encodes off-lock: at 100k positions, **2 µs** clone, 130 ms encode, 38 ms write
and 6.28 MB, with an overlapping write copying the state in ~8 ms. `/metrics` exposes
`options_snapshot_*` and `options_apply_cow_*`; the 1M-position acceptance rerun remains part of
#57. The per-contract `(contract,user)` index, incremental open-interest counters and indexed
history pages keep risk/console/order reads off full-map scans.

**Ledger-only order entry (OrbStack lab).** The ledger API coalesces every `Submit` that queued
behind the in-flight write into one `Batch` Raft entry. The BFF commits the durable reservation and
returns `202`; execution (the dispatcher's engine write and bind) is a separate, later step.

| Workload | Result |
|---|---:|
| Durable `PlaceIntent` over gRPC, C=1 / 8 / 32 / 64 / 256 | 61.6 / 1,889 / 5,047 / **8,010** / **16,258** intents/s |
| BFF placements (IOC, in-cluster HTTP), C=1 / 8 / 32 / 64 / 128 | 220 / 844 / 2,795 / 4,244 / **6,752** orders/s |
| BFF placements, C=128 with two BFF replicas | **8,907** orders/s |
| Execution drain, one engine write + one bind per record | ~20–25 orders/s against the lab engine's every-append fsync |

The `202` contract is a durable reservation, not a fill: the dispatcher performs one engine write
and one ledger bind per outbox record
([`docs/QUEUE_OF_QUEUES.md`](./docs/QUEUE_OF_QUEUES.md)). These are OrbStack lab numbers with three
voters and every-append fsync, not the Apple M4 reference machine; method and per-concurrency
percentiles are in [`docs/ORDER_SYSTEM_BENCH.md`](./docs/ORDER_SYSTEM_BENCH.md).

**Order-book and apply-path performance.** Indexed parked stops, GTD deadlines and pegged orders
remove three scans from every request; responses are built only when a client is waiting.

| Workload | Result |
|---|---:|
| Order-book deep sweep (100 levels) | 11.66M fills/s |
| Order-book deep cancels | 19.63M cancels/s |
| BBO advance / BBO query | 20.37M advances/s / 434.5M queries/s |
| Realistic mixed replay (add/cancel/amend/stop/iceberg/taker) | 3.09M ops/s |
| Peg discovery, 5k-order book, no pegs | 0.41 µs/apply |
| Peg discovery, 32 pegged orders | 2.3 µs/apply |
| `apply_path` allocations per entry (rest / cancel / fill) | 0.17 / 0.00 / 1.00 |
| Replicated writes, 512 in flight (pre-connected) | 114,484 writes/s, p99 5.76 ms |
| Replicated writes, 1,024 in flight (pre-connected) | 99,330 writes/s, p99 8.74 ms |
| Replicated sequential 128-order batches | 227,319 orders/s |
| Local-lease linearizable reads (1 / 64 readers) | 27,357 / 56,924 reads/s; p50 34.8 / 53.5 µs |
| Local-lease follower reads (1 / 64 readers) | 12,564 / 39,473 reads/s; p50 78.4 / 198.1 µs |
| Market-data feed (null sink) | 495k fills/s, 0 drops at an 8,192-frame queue |
| WAL append / read, no fsync (storage-only) | 2.15M / 5.66M entries/s |

Book-only figures are best-case single-process order-book numbers, not end-to-end capacity. The
four-node rows use a 3-of-4 quorum on loopback with all nodes in one process; they do not model
cross-host network latency, independent disk contention or host failure. Pre-connected writes
plateau at 512–1,024 in flight. Every-append durability is much lower on the single-node sequential
path (262 writes/s), while 100 × 32 batches reach 180k orders/s on one node; see PERFORMANCE.md
for that trade-off.

**Recommended production profile.** For maximum throughput, leave `RAFT_WAL_FSYNC_MS` unset
(default; requires at least four voters), keep `RAFT_CORE_WORKERS` unset and the OpenRaft
`300/1/0` defaults, and use `/write_batch` with 32–128 orders. The server caps concurrent
`/write` and `/write_batch` requests at 1,024 per node by default; excess requests receive `429`
and should be retried with backoff. Lower `--max-inflight-writes` to `512` for a tighter tail at
roughly 1,024 concurrent clients, or set it to `0` to disable rejection. Keep the default local-lease
reads only when NTP/PTP keeps clock drift bounded; otherwise set `--read-policy read_index`.
If acknowledged writes must survive an unclean crash, set `RAFT_WAL_FSYNC_MS=0` and batch writes
to amortize the fsync. Do not use the 10 ms fsync mode, 1 ms batch linger, 1,024-entry
payload/purge settings, async WAL or thin LTO; none beat the defaults. See
[production configuration decisions](./docs/PERFORMANCE.md#production-configuration-decisions-2026-11-08).

## 🔭 Observability UI

One Grafana dashboard covers Raft and market-data rates, scrape health, alerts, operator
reconcile/rollout counters and perp worker health. A `ledger-probe` Deployment also exercises the
BFF's 202 handoff and asserts the ledger's `Σ user + clearing = 0` invariant every 60 s;
`LedgerProbeDown`, `LedgerHandoffProbeFailed`, `LedgerClearingImbalance` and `LedgerProbeStale` alert on failures. The
lab stack is
[`k8s_control_plane/deploy/prometheus/`](./k8s_control_plane/deploy/prometheus) plus the
JSON→text bridge for engine/market-data `/metrics`. Installation, verification and the other views
are in [`docs/OBSERVABILITY.md`](./docs/OBSERVABILITY.md).

![Grafana lab observability dashboard](./docs/grafana-observability.png)

<a name="documentation-and-testing"></a>
## 📚 Documentation and testing

**Service overviews**
- [Spot documentation](./docs/spot/README.md) — fee deduction, ledger design, Raft implementation, recovery and pipeline latency.
- [Perpetual documentation](./docs/perp/README.md) — design, MVP, scale audit, industry notes, mark price and liquidation/funding.
- [Options documentation](./docs/options/README.md) — survey, feature inventory, design principles and open decisions.
- [Perpetual service](./perp_ledger/README.md) — ledger, margin/risk, mark, funding, liquidation/ADL, router, bridge, API and commands.
- [Options service](./options_ledger/README.md) — ledger, contracts/risk, premium and stress margin, dispatcher/ingestor/bridge, expiry settlement, API and commands.
- [Spot service](./ledger/README.md) — accounts/holds, order intent/outbox, dispatcher, ingestor, HA, reconcile and scaling.
- [Perpetual V1 MVP](./docs/perp/PERPETUAL_MVP.md) — one-command stack, wallet bridge, trade and position walkthrough.
- [Perpetual design record](./docs/perp/PERPETUAL_DESIGN.md) — position/margin, mark/funding, liquidation/insurance/ADL, bridge and the open decision log (current contract: [`perp_ledger/README.md`](./perp_ledger/README.md)).
- [Perpetual scale audit](./docs/perp/PERPETUAL_SCALE_AUDIT.md) — thousands of symbols, ~1M positions, WAL/snapshot and sharding math.
- [Perpetual industry notes](./docs/perp/PERPETUAL_INDUSTRY_NOTES.md) — Binance/OKX/Bybit/Hyperliquid/dYdX/Deribit mechanics and sources.
- [Options system design](./docs/options/OPTIONS_SYSTEM_DESIGN.md) — V1 component architecture, contract-family supervisor, separate ledger, pricing/risk, expiry settlement and phased gates.
- [Options survey](./docs/options/OPTIONS_SYSTEM_SURVEY.md) — condensed market/feature survey, design principles, reuse map and outcomes of decisions O1–O12.
- [Mark price](./docs/perp/MARK_PRICE.md) — formula, source policy, error codes and worked example.
- [Liquidation and funding](./docs/perp/LIQUIDATION_AND_FUNDING.md) — auction, ADL, insurance, socialized loss and funding sweeps.
- [Ledger recovery matrix](./docs/spot/LEDGER_RECOVERY_MATRIX.md) — crash, eviction, quarantine and resync scenarios.
- [Spot ledger design](./docs/spot/IN_MEMORY_ASSET_MANAGEMENT.md) — condensed design decisions, holds/double-entry rationale, cross-cell and database-projection contracts and open items (current contract: [`ledger/README.md`](./ledger/README.md)).
- [Ledger Raft implementation](./docs/spot/LEDGER_RAFT_IMPLEMENTATION.md) — historical blueprint and architecture/reuse decisions (current contract: [`ledger/README.md`](./ledger/README.md)).
- [Ledger scale design](./docs/LEDGER_SCALE_DESIGN.md) — shared spot/perp #43 storage and partitioning design, sizing, cross-cell settlement and the Archify diagram; implementation deferred.
- [Ledger user-ID sharding and migration](./docs/LEDGER_USER_SHARDING_DESIGN.md) — unified spot/perpetual/options catalog routing, fenced shadow migration (split/carve/merge), cross-shard clearing/transfers/funding/expiry/risk and rollout gates.
- [Backup and restore](./docs/RAFT_BACKUP_RESTORE.md) — the shared drill contract and per-service state digests.

**Shared platform**
- [Supply chain](./.github/workflows/security.yml) — SHA-pinned Actions, digest-pinned base images, `scripts/check-pins.py`, RustSec `cargo audit` and SPDX SBOM artifacts.
- [Engine README](./match_engine/README.md) — build/run, engine configuration and internals.
- [API](./docs/API.md) — HTTP application/admin routes, the gRPC Raft service and `MatchEngineApi`.
- [Product API reference](./docs/API_REFERENCE.md) — Spot, Perpetual and Options BFF REST, the shared public market-data WebSocket, the unified desk private stream and the options listen-key stream.
- [Storage](./docs/STORAGE.md) — WAL, snapshots, recovery and dump tools.
- [Matching](./docs/MATCHING.md) — order types and amendment rules.
- [Match-result delivery](./docs/MATCH_RESULTS.md) — events, cursors and idempotency.
- [Testing](./docs/TESTING.md) — cluster suite, replay matrix and failure tests.
- [Performance](./docs/PERFORMANCE.md) — measured baselines and methodology.
- [Placement benchmark](./docs/ORDER_SYSTEM_BENCH.md) — ledger-only order-entry throughput, fsync modes and execution latency.
- [Queue-of-queues batching](./docs/QUEUE_OF_QUEUES.md) — the implemented submit coalescer and the dispatcher/ingestor batching design.
- [Market-data on Kubernetes](./docs/AERON_K8S_MESSAGE_BUS.md) — message bus, multicast constraints and scale-out profiles.
- [Historical bars](./docs/HISTORICAL_BARS.md) — TDengine schema, exact-decimal contract, HA contract and measurements; the [interactive Archify export](./docs/historical-bars-tdengine.html) is checked in beside its PNG preview.
- [Lab observability](./docs/OBSERVABILITY.md) — metrics-server for HPA CPU, Prometheus bridge, operator metrics, alerts, Grafana dashboard and Loki log shipping.
- [Runbook](./docs/RUNBOOK.md) — cluster, upgrade, migration and recovery procedures.
- [Third-party investigations](./docs/THIRD_PARTY_INVESTIGATION.md) — condensed external-engine survey: verdicts, transferable lessons and guardrails.
- [TODO](./TODO.md) — current priorities and roadmap.

```shell
cargo test --manifest-path match_engine/Cargo.toml --locked
cargo test --manifest-path k8s_control_plane/Cargo.toml --locked
cargo test --manifest-path market_data_system/Cargo.toml --locked
cargo test --manifest-path order_system/Cargo.toml --locked
cargo test --manifest-path ledger/Cargo.toml
cargo test --manifest-path perp_ledger/Cargo.toml --locked
cargo test --manifest-path options_ledger/Cargo.toml --locked
```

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
