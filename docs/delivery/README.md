# Delivery futures documentation

> **Status (2026-12-21): design proposal only.** These documents define the COIN-M-style delivery
> futures product and the implementation/reuse plan. No `delivery_ledger` crate, CRD, wire/snapshot
> version, worker binary, BFF target or engine configuration has been added yet. The design borrows
> as much as possible from the existing perpetual and options implementations; the exact
> source-code reuse map is in [`DELIVERY_FUTURES_REUSE_MAP.md`](./DELIVERY_FUTURES_REUSE_MAP.md).

## Product in one paragraph

Delivery futures are **dated, cash-settled, inverse (coin-margined) futures** modelled on Binance's
COIN-M quarterly contracts (for example `BTCUSD_QUARTER` / `BTCUSD_YYMMDD`). They are quoted in USD
per base coin, posted and settled in the base coin (BTC/ETH/etc.), and have an integer contract
multiplier (100 USD for BTC/ETH, 10 USD for altcoins). They expire on the **last Friday of March,
June, September and December at 08:00 UTC**, enter **close-only 10 minutes before delivery**, cancel
working orders at expiry, and settle all open positions at the **arithmetic mean of the index every
second over the last 30 minutes** (07:30–08:00 UTC; 1,800 samples). There is **no funding**; the
futures basis converges to spot at delivery. Trading fees, settlement fees (same rate as taker),
margin and PnL are all in the base coin. Mark price is `index + 30-second moving-average basis`
outside the final 30 minutes and a running index average inside the final 30 minutes.

This is different from both existing derivative products:

| Product | Collateral / settlement | Expiry | PnL / margin | Risk / settlement |
|---|---|---|---|---|
| **Perpetual** (existing) | USDT (linear) | none | linear base-quantity PnL, isolated USDT margin, funding every interval | mark-triggered liquidation auction, ADL, insurance |
| **Options** (existing) | USD/USDT premium | per contract (daily/expiry) | premium + stress-based short margin | off-ledger Black-Scholes pricer, expiry worker, intrinsic cash settlement |
| **Delivery futures** (proposed) | base coin (inverse) | quarterly, current + next quarter | inverse contract-multiplier PnL, tiered base-coin IM/MM, no funding | delivery mark/window average, close-only cutoff, expiry settlement, insurance/shortfall, inverse liquidation/ADL |

## Document map

- [`DELIVERY_FUTURES_SURVEY.md`](./DELIVERY_FUTURES_SURVEY.md) — Binance COIN-M quarterly
  mechanics, contract specs, inverse formulas, mark/settlement formulas, lifecycle, risk/ADL/fees,
  source notes, and a side-by-side comparison with our perpetual and options implementations.
- [`DELIVERY_FUTURES_DESIGN.md`](./DELIVERY_FUTURES_DESIGN.md) — proposed architecture, decisions
  D1–D16, ledger state machine, data model, accounting/math, workers, control plane, BFF/API,
  market data, lifecycle flows, failure/recovery invariants, tests and phased delivery.
- [`DELIVERY_FUTURES_REUSE_MAP.md`](./DELIVERY_FUTURES_REUSE_MAP.md) — exact source-code reuse map:
  what to depend on unchanged, what to copy from `perp_ledger/` and `options_ledger/`, what to adapt
  for inverse/expiry math, what to extract into shared crates, and the new file layout.

## Proposed decisions at a glance

| # | Decision | Recommendation |
|---|---|---|
| D1 | Ledger isolation | New `delivery_ledger` crate, separate OpenRaft group, wire **v1** / snapshot **v1** (`MRDLVSNAP`), independent release train |
| D2 | Cell boundary | One `DeliveryLedgerService` cell per collateral asset/underlying (for example `delivery-btc`) holding current + next quarter contracts |
| D3 | Margin V1 | Isolated, one-way net position in base coin; cross/hedge/portfolio margin deferred |
| D4 | Collateral | Base coin only via the existing idempotent spot bridge (`shared/ledger-kit::bridge`), one escrow user |
| D5 | Contract/engine | One single-symbol engine per delivery contract, placed in an existing packed supervisor shard per coin (dedicated shard fallback) |
| D6 | Mark/settlement | `delivery-mark`: index + 30s SMA basis; running index average in final 30 min; 1,800-sample settlement window; source-quorum fallback for lab/DR |
| D7 | Expiry lifecycle | Reuse options phase machine: Listed → Trading → CloseOnly (T-10m) → ExpiryHalt/cancel → Settling (paged) → Settled/Delisted |
| D8 | Listing/rollover | Quarterly calendar in the existing operator (borrow options planner); current + next quarter; `BTCUSD_QUARTER` alias resolves to current quarter; zero-restart config reload |
| D9 | Workers | One `delivery-worker-supervisor` per cell (borrow options supervisor) hosting dispatcher, ingestor, bridge, expiry, mark and liquidator children; no funding worker |
| D10 | BFF/API | Add `Product::Delivery` to order-system; native `/delivery/v1` first; optional Binance COIN-M `/dapi/v1` adapter later |
| D11 | Risk/liquidation | Adapt perp liquidator/auction/ADL/backstop to inverse math; stop new liquidation at ExpiryHalt; settlement handles residual |
| D12 | Settlement accounting | User balance never negative; insurance pool draws + recorded shortfall; ADL/liquidation happens before expiry; no post-expiry ADL in V1 |
| D13 | State/snapshot | Copy perp state/snapshot patterns first; add inverse math and contract status/settlement; consider options COW snapshot only if scale requires |
| D14 | Sharding/routing | Reuse perp D11 user-range cells and D21 router/posting model; one cell in V1 |
| D15 | Shared extraction | Reuse `shared/ledger-kit` and `shared/service` directly; copy perp/options modules first, extract worker supervisor/quorum helpers once stable |
| D16 | API compatibility | Native delivery routes + terminal first; Binance-compatible COIN-M REST/WS subset is a thin later adapter |

## Open decisions to confirm before implementation

1. **Index sources:** Binance COIN-M uses a **BTC/USD** index (not BTC/USDT). Our existing
   `perp-mark` adapters aggregate USDT-margined venues. Do we add USD venues (Coinbase/Bitstamp/
   Kraken) or use a documented USDT-index proxy for V1? D6 assumes configurable sources; V1 should
   prefer real USD sources where available.
2. **Cross margin:** Binance COIN-M supports cross and isolated margin, one-way and hedge modes.
   V1 proposes isolated one-way to reuse perp; cross-margin across delivery contracts (and later
   with a coin-margined perp) is a Phase 2 product decision.
3. **Settlement waterfall:** confirm whether V1's "insurance + recorded shortfall, no post-expiry
   ADL" is acceptable, or whether delivery settlement must also socialize losses across winning
   positions before payout.
4. **Listing planner scope:** confirm whether V1 needs automatic quarterly listing/rollover on day
   one (borrow options planner) or a static `contracts` list with manual quarterly onboarding.
5. **API compatibility:** confirm whether a Binance COIN-M-compatible `/dapi/v1` surface is required
   for V1 or can follow the native `/delivery/v1` surface.
6. **Shared extraction timing:** confirm whether to extract `worker-supervisor` and settlement
   quorum helpers into shared crates before or after the first delivery vertical slice.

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
