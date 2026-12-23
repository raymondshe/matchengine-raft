# Delivery futures documentation

> **Status (2026-12-22): V1 implemented end to end in the OrbStack lab.** The
> [`delivery_ledger/`](../../delivery_ledger/README.md) crate implements wire **v1** / snapshot
> **v1** (`MRDLVSNAP`) with inverse math, contract lifecycle, base-coin margin/PnL, paged
> settlement, snapshots and all off-ledger workers. `order_system/` adds `Product::Delivery`,
> inverse freeze/economics, shared order + conditional + wallet routes and native `/delivery/v1`
> reads; `trading_terminal/` adds the Delivery page; `k8s_control_plane/` manages
> `DeliveryLedgerService` cells and per-cell worker supervisors. The quickstart lab runs BTC and
> ETH current + next quarter contracts with live Binance spot-index marks (mockIndex only in
> offline mode; live fetch failures publish unhealthy marks), a packed supervisor engine shard and
> per-cell worker supervisors. The operator also ships the opt-in quarterly listing/rollover
> planner, delivery `LiveContract`/`MarketDataRegistration` projections with derived mark sources,
> and `backup --kind delivery-ledger`; `/dapi/v1` compatibility, SMA-basis mark refinement and
> production hardening drills remain planned.

## Architecture

<a href="../delivery-futures.html"><img src="../delivery-futures.png" alt="Delivery futures V1 architecture: BFF/API/terminal, per-coin delivery ledger cells, a worker supervisor hosting dispatcher, ingestor, bridge, mark, expiry and liquidator children, spot escrow bridge, packed supervisor engine shards and the Lease-elected operator with DeliveryLedgerService" width="1000"></a>

<p align="center"><em>Delivery futures V1: one inverse delivery ledger cell per collateral coin,
one supervisor-managed worker set per cell, a packed supervisor engine shard, the shared spot
escrow bridge and the Lease-elected control plane. 🖼️ <a href="../delivery-futures.html">Open the
interactive diagram</a>.</em></p>

## Current implementation

| Surface | Implemented |
|---|---|
| Ledger (`delivery_ledger/`) | Separate OpenRaft group, wire v1 / snapshot v1 (`MRDLVSNAP`), inverse contract-multiplier math, tiered base-coin IM/MM with maintenance amount, harmonic entry price, base-coin fees/PnL, mark checkpoints/risk index, liquidation auction/ADL/backstop, spot escrow bridge, D21 router bindings/postings, paged idempotent settlement, insurance/shortfall, status/metrics/console and CLI |
| Workers (`delivery_ledger/src/bin/`) | `delivery-dispatcher`, `delivery-ingestor`, `delivery-bridge`, `delivery-mark`, `delivery-expiry`, `delivery-liquidator` and `delivery-worker-supervisor`; one supervisor pod per cell hosts the six children and rolls child config changes without a pod restart |
| Mark/settlement | `delivery-mark` publishes `mark = index` with funding/basis fields pinned to zero; `--live` reads Binance spot quotes (`BTCUSDT`/`ETHUSDT` USD proxies), publishes an unhealthy error view without checkpointing when a live fetch fails, and never falls back to `mockIndex` in live mode (offline mode without `--live` publishes deterministic `mockIndex` marks with `sources: ["mock"]`). It keeps a rolling 1-second sample window (30 minutes / 1,800 samples by default) and serves `/v1/marks`, `/v1/mark/{contract}` and `/v1/settlement/{contract}` |
| Lifecycle | `Trading` → `CloseOnly` at cutoff → `ExpiryHalt` with working-order cancel/force-expire → paged `SettleDeliveryBatch` at the rolling index mean → `Settled` → `Delisted` after retention; no funding state, commands or worker |
| BFF (`order_system/`) | `Product::Delivery` target fields, `PlaceDeliveryIntent` and base-coin holds (reduce-only orders hold only the base-coin fee reserve), contract-status and mark health/freshness/price-band gates, inverse ticket/state economics, shared order/cancel/amend/conditional/state routes, delivery wallet bridge transfers (`account: "delivery"`), and read-only `/delivery/v1/{contracts,mark/{symbol},positions,account,orders,settlements}` |
| Terminal (`trading_terminal/`) | Delivery tab, date-qualified contract selector (`BTCUSD_QUARTER · 2026-12-25`), contract strip (phase, countdown, expiry/last-trade/settlement, multiplier, margin asset, mark/basis), inverse contract ticket, positions/orders, wallet Delivery account and spot↔delivery collateral transfer; responsive header keeps tabs/selector separate |
| Control plane (`k8s_control_plane/`) | `DeliveryLedgerService` CRD (`delivery-ledgerservices.matching.io`) with validation, catalog/store/API wiring and `GET/POST/PUT/DELETE`, manifests, pause/resume, upgrade/rollback, console proxy and `POST .../contracts/{contract}/close` (`adminClose`/`adminClosePrice`, `retiredContracts` history); operator status and rendered ledger StatefulSet/Services/PDB/NetworkPolicy/bootstrap and worker ConfigMaps, per-cell worker-supervisor Deployment, console and mark Service; `OrderSystem.spec.deliveryDiscovery` renders dynamic `delivery-targets.json` (static targets retained); optional `spec.listing` materializes current + next quarter `TradingSymbol`/`SymbolDeployment`/`SymbolRoute` objects deterministically, updates `spec.contracts` for alias rollover and retires expired generated symbols while keeping bindings until ledger `Delisted`. Delivery contracts project to `LiveContract` (`product: delivery`, tombstoned on removal) and per-contract `MarketDataRegistration`; the market-data renderer derives delivery mark sources from `DeliveryLedgerService` cells; the engine NetworkPolicy admits delivery workers on gRPC and control-plane supervisor `/processes` (`9090`). Admin close expires orders, cancels conditionals, settles positions, releases holds/margin and delists; the operator drains workers/configs/targets/registrations/engine children (60 s grace) before deleting generated CRs while retaining ledger settlement history. `backup --kind delivery-ledger` selects delivery PVCs (`match-delivery-ledger`), bundles the catalog and supports restore drills. The embedded **delivery** GUI view lists cells, voters, contracts (alias, dated symbol, expiry, status and mark), worker supervisor children, asset/escrow, phase/conditions and guarded upgrade/rollback/pause/resume/CR-editor/delete actions with manifests/console links; global search includes delivery cells. Dry-run kind remains a follow-up |
| Quickstart lab | `match-quickstart` runs `delivery-btc` and `delivery-eth` cells with contracts `1`/`2`, symbols `101–104`, engine slots `21301–21304`, API ports `7500`/`7510` and mark ports `7505`/`7515`; terminal at `/?view=delivery`, BFF at `:18081` |

Not yet implemented: 30-second SMA basis mark refinement, multi-venue USD index aggregation,
Binance COIN-M `/dapi/v1` compatibility and the full scale/failure-drill acceptance matrix.
The quarterly planner is opt-in (`spec.listing.enabled`); checked-in static `contracts` remain
supported. Spot, perpetual and options release trains remain unaffected; the delivery release
train is separate (no mixed-version rolling upgrades).

## Product in one paragraph

Delivery futures are **dated, cash-settled, inverse (coin-margined) futures** modelled on Binance's
COIN-M quarterly contracts (for example `BTCUSD_QUARTER` / `BTCUSD_YYMMDD`). They are quoted in USD
per base coin, posted and settled in the base coin (BTC/ETH/etc.), and have an integer contract
multiplier (100 USD for BTC/ETH, 10 USD for altcoins). They expire on the **last Friday of March,
June, September and December at 08:00 UTC**, enter **close-only 10 minutes before delivery**, cancel
working orders at expiry, and settle all open positions at the **arithmetic mean of the index every
second over the last 30 minutes** (07:30–08:00 UTC; 1,800 samples). There is **no funding**; the
futures basis converges to spot at delivery. Trading fees, settlement fees (same rate as taker),
margin and PnL are all in the base coin. The design mark is `index + 30-second moving-average basis`
outside the final 30 minutes and a running index average inside the final 30 minutes; the current
V1 `delivery-mark` publishes `mark = index` and keeps the same 1,800-sample settlement window.

This is different from both existing derivative products:

| Product | Collateral / settlement | Expiry | PnL / margin | Risk / settlement |
|---|---|---|---|---|
| **Perpetual** (implemented) | USDT (linear) | none | linear base-quantity PnL, isolated USDT margin, funding every interval | mark-triggered liquidation auction, ADL, insurance |
| **Options** (implemented) | USD/USDT premium | per contract (daily/expiry) | premium + stress-based short margin | off-ledger Black-Scholes pricer, expiry worker, intrinsic cash settlement |
| **Delivery futures** (implemented) | base coin (inverse) | quarterly, current + next quarter | inverse contract-multiplier PnL, tiered base-coin IM/MM, no funding | delivery mark/window average, close-only cutoff, expiry settlement, insurance/shortfall, inverse liquidation/ADL |

## Document map

- [Interactive architecture diagram](../delivery-futures.html) and [PNG](../delivery-futures.png).
- [`DELIVERY_FUTURES_SURVEY.md`](./DELIVERY_FUTURES_SURVEY.md) — Binance COIN-M quarterly
  mechanics, contract specs, inverse formulas, mark/settlement formulas, lifecycle, risk/ADL/fees,
  source notes, and a side-by-side comparison with our perpetual and options implementations.
- [`DELIVERY_FUTURES_DESIGN.md`](./DELIVERY_FUTURES_DESIGN.md) — architecture, decisions D1–D16,
  ledger state machine, data model, accounting/math, workers, control plane, BFF/API, market data,
  lifecycle flows, failure/recovery invariants, tests and phased delivery.
- [`DELIVERY_FUTURES_REUSE_MAP.md`](./DELIVERY_FUTURES_REUSE_MAP.md) — source-code reuse map and
  implemented crate/bin layout.

## Decisions at a glance

| # | Decision | Implemented as |
|---|---|---|
| D1 | Ledger isolation | `delivery_ledger` crate, separate OpenRaft group, wire **v1** / snapshot **v1** (`MRDLVSNAP`), independent release train |
| D2 | Cell boundary | `DeliveryLedgerService` cell per collateral asset/underlying (`delivery-btc`, `delivery-eth`) holding current + next quarter contracts |
| D3 | Margin V1 | Isolated, one-way net position in base coin; cross/hedge/portfolio margin deferred |
| D4 | Collateral | Base coin only through the existing idempotent spot bridge (`shared/ledger-kit::bridge`), one escrow user per cell |
| D5 | Contract/engine | One single-symbol engine per contract in a packed supervisor shard (`quick-delivery` slots for current+next quarter); dedicated shard remains available |
| D6 | Mark/settlement | `delivery-mark` index/mock + rolling 1,800-sample settlement mean; V1 mark equals index, multi-venue/SMA-basis refinement deferred |
| D7 | Expiry lifecycle | `Listed → Trading → CloseOnly → ExpiryHalt → Settling → Settled → Delisted` with cancel grace, paged settlement and retention |
| D8 | Listing/rollover | Opt-in operator quarterly planner materializes current + next quarter with deterministic ids/slugs, promotes next to current, updates aliases and retires expired generated symbols; static `contracts` remain supported |
| D9 | Workers | One `delivery-worker-supervisor` per cell hosting dispatcher, ingestor, bridge, mark, expiry and liquidator children; no funding worker |
| D10 | BFF/API | `Product::Delivery`, native `/delivery/v1` reads, shared order/cancel/amend/conditional/wallet routes; `/dapi/v1` adapter deferred |
| D11 | Risk/liquidation | Inverse liquidation sizing/auction/ADL/backstop; liquidator stops at `ExpiryHalt`; settlement handles residual |
| D12 | Settlement accounting | User balance never negative; insurance pool draws + recorded shortfall; liquidation runs before expiry; no post-expiry ADL in V1 |
| D13 | State/snapshot | Perp-derived state/snapshot with delivery contract status/settlement and canonical validation; options COW snapshot deferred |
| D14 | Sharding/routing | D21 user-range cells and router bindings/postings; quickstart runs one voter per cell |
| D15 | Shared extraction | Reuses `shared/ledger-kit` and `shared/service`; product schemas stay local |
| D16 | API compatibility | Native delivery routes + terminal first; Binance COIN-M `/dapi/v1` compatibility later |

## Remaining work

1. **Mark/index refinement:** multi-venue USD index and 30-second SMA basis mark (the current V1
   mark is `index` with a Binance spot USD proxy; deterministic offline mode uses per-contract
   `mockIndex`).
2. **Hardening:** scale/soak, 1M-position settlement drill, failure/restart drills and acceptance
   evidence.
3. **Optional Binance COIN-M compatibility:** `/dapi/v1` REST/WS adapter.

## Related documents

- Perpetual: [`../perp/PERPETUAL_DESIGN.md`](../perp/PERPETUAL_DESIGN.md),
  [`../perp/MARK_PRICE.md`](../perp/MARK_PRICE.md),
  [`../perp/LIQUIDATION_AND_FUNDING.md`](../perp/LIQUIDATION_AND_FUNDING.md),
  [`../../perp_ledger/README.md`](../../perp_ledger/README.md).
- Options: [`../options/OPTIONS_SYSTEM_DESIGN.md`](../options/OPTIONS_SYSTEM_DESIGN.md),
  [`../options/OPTIONS_DAILY_EXPIRY.md`](../options/OPTIONS_DAILY_EXPIRY.md),
  [`../options/OPTIONS_ENGINE_GROUPING.md`](../options/OPTIONS_ENGINE_GROUPING.md),
  [`../options/OPTIONS_MARGIN_AND_LEVERAGE.md`](../options/OPTIONS_MARGIN_AND_LEVERAGE.md),
  [`../../options_ledger/README.md`](../../options_ledger/README.md).
- Platform: [`../LEDGER_USER_SHARDING_DESIGN.md`](../LEDGER_USER_SHARDING_DESIGN.md),
  [`../CONTRACT_BILLBOARD.md`](../CONTRACT_BILLBOARD.md),
  [`../MARKET_DATA_DISCOVERY.md`](../MARKET_DATA_DISCOVERY.md),
  [`../ETCD_STORAGE.md`](../ETCD_STORAGE.md),
  [`../PERFORMANCE.md`](../PERFORMANCE.md),
  [`../API_REFERENCE.md`](../API_REFERENCE.md).
