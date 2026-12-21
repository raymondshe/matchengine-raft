# Delivery futures product survey and perpetual/options comparison

> **Status (2026-12-21): design input, public-source survey.** This document records the Binance
> COIN-M quarterly delivery futures mechanics we are designing against and compares them with the
> existing Matchengine perpetual and options implementations. The design proposal is in
> [`DELIVERY_FUTURES_DESIGN.md`](./DELIVERY_FUTURES_DESIGN.md); the source-code reuse plan is in
> [`DELIVERY_FUTURES_REUSE_MAP.md`](./DELIVERY_FUTURES_REUSE_MAP.md). Binance parameters (fees,
> leverage tiers, listing dates, price limits, exemptions) are policy inputs and must stay
> configurable; they change over time.

## 1. Reference product and sources

The user-facing reference is Binance's COIN-M delivery futures page
<https://www.binance.com/en/cmfutures/BTCUSD_QUARTER>. `BTCUSD_QUARTER` is the UI alias for the
front/current-quarter contract; Binance's API exposes canonical dated symbols such as
`BTCUSD_200925` / `BTCUSD_260327` with `contractType` `CURRENT_QUARTER` or `NEXT_QUARTER` (and
`PERPETUAL` for the perpetual sibling).

Primary Binance sources used:

- [Binance, *A Quick Guide to Coin-Margined Quarterly Contracts*](https://www.binance.com/en/support/faq/detail/d33f37e2c7fe4da3b35ffc904e8fbab5)
  (updated 2026-01-02): contract multiplier, inverse notional/PnL, BTC collateral, settlement fee.
- [Binance, *Delivery and Settlement of Quarterly Futures*](https://www.binance.com/en/support/faq/detail/a3401595e1734084959c61491bc0dbe3)
  (updated 2026-01-02): last-Friday quarterly expiry at 08:00 UTC, 30-minute/1,800-sample
  settlement price, close-only last 10 minutes, settlement fee and realized PnL formula.
- [Binance, *Mark Price and Price Index of COIN-Margined Contracts*](https://www.binance.com/en/support/faq/detail/fff6ec1b3f5845d19f1fb924644a0877)
  (updated 2026-01-14): index sources, 30-second moving-average basis, delivery-day mark formula.
- [Binance, *Binance COIN-Margined Futures Contract Specifications*](https://www.binance.com/en/support/faq/detail/a4470430e3164c13932be8967961aede):
  links to the contract specifications, trading parameters, leverage/margin and liquidation pages.
- [Binance, *Leverage & Margin of Futures Contracts*](https://www.binance.com/en/futures/trading-parameters/quarterly/leverage-margin)
  and [*Leverage and Margin in Coin-Margined Futures Contracts*](https://www.binance.com/en/support/faq/detail/be2c7d9d95b04a7e8044ed02dd7dfe5c)
  (updated 2026-01-20): tiered leverage, initial/maintenance margin, tax-bracket maintenance amount.
- [Binance, *How to Calculate Liquidation Price of Coin-M Futures Contracts*](https://www.binance.com/en/support/faq/detail/ceccfcfb4e3a45e3b48b0b1bb1a8ae46)
  (updated 2026-01-02): inverse maintenance-margin/liquidation formula inputs.
- [Binance, *Trading Rules of COIN-Margined Contracts*](https://www.binance.com/en/futures/trading-parameters/quarterly):
  per-symbol tick/step, price bands, max orders, market-order bounds, price-protection threshold.
- [Binance, *COIN-M Futures Trading Fee Rate*](https://www.binance.com/en/fee/deliveryFee) and
  [*Fee Structure & Fee Calculations*](https://www.binance.com/en/support/faq/detail/360033544231)
  (updated 2026-05-01): maker/taker tiers, base-coin fee formula, settlement fee = taker.
- [Binance, *Introduction to Futures Insurance Funds*](https://www.binance.com/en/support/faq/detail/360033525371),
  [*What Is Auto-Deleveraging (ADL) and How Does It Work?*](https://www.binance.com/en/support/faq/detail/360033525471),
  and [*Binance Futures Liquidation Protocols*](https://www.binance.info/en/support/faq/detail/360033525271):
  liquidation IOC, bankruptcy price, insurance fund, ADL ranking and shared coin-margined insurance.
- [Binance Developer Docs, COIN-M market data REST API](https://developers.binance.com/en/docs/catalog/core-trading-derivatives-trading-coin-m-futures/api/rest-api/market-data)
  and [common definitions](https://developers.binance.com/en/docs/products/derivatives-trading-coin-futures/common-definition):
  `exchangeInfo`, contractType enum, filters, order types, precision fields, `deliveryDate`.
- Binance listing announcements (e.g., [Quarterly 0925 listing](https://www.binance.com/en/support/announcement/detail/39998757afa54c85a80091896cecd62b),
  2026-03-19): current 2026 examples show COIN-M BTC/ETH quarterly max leverage 50x, BNB/XRP/SOL
  quarterly max leverage 20x, tick sizes 0.1/0.01/0.01/0.0001/0.01, close-only 10 minutes before
  delivery.
- Binance Clearing Procedures PDF excerpt (COIN-M delivery sections): corroborates 08:00 UTC
  (12:00 UTC+4) delivery, 30-minute arithmetic-mean index, realized PnL formula and settlement fee.

Two source discrepancies were found and resolved for this design:

1. **Settlement window:** the older *Quick Guide* says "index-based last-hour moving average
   price", while the dedicated *Delivery and Settlement* FAQ (updated 2026-01-02), the
   *Mark Price* FAQ (updated 2026-01-14) and the Clearing Procedures all specify **30 minutes**
   (07:30–08:00 UTC, 1,800 one-second index samples). We use the **30-minute/1,800-sample** rule.
2. **Speed-bump/leverage/fee policy:** Binance changes these by announcement. We keep every value
   in the contract spec/control plane rather than hardcoding it; the numbers below are reference
   defaults.

## 2. Binance COIN-M delivery futures mechanics

### 2.1 Product shape

| Property | Binance COIN-M delivery futures | Design implication |
|---|---|---|
| Quote | USD per base coin (e.g., BTC/USD) | Engine price is USD; `quote_asset` is USD (not USDT) |
| Collateral / margin asset | Base coin (BTC, ETH, BNB, XRP, SOL) | Ledger collateral, margin, fees, PnL and insurance are in base coin |
| Settlement | Cash-settled in the base coin | No physical delivery; close position at settlement price in base coin |
| Contract unit | Integer contracts; BTC/ETH multiplier **100 USD**, altcoins **10 USD** | Ledger tracks signed contract count; engine volume is contracts; multiplier converts to USD notional |
| Tick / quantity step | e.g., BTC 0.1 USD, ETH/BNB/SOL 0.01, XRP 0.0001; quantity step 1 contract; min 1 contract | Engine `price_tick` / `qty_step`; BFF validates before hold/intent |
| Expiry cycle | Last Friday of March, June, September, December at **08:00 UTC** | Quarterly calendar in operator/planner; `expiry_ts`/`last_trade_ts` |
| Live contracts | Current quarter and next quarter (`CURRENT_QUARTER`, `NEXT_QUARTER`); new next-quarter listed after current expires | One ledger cell per collateral coin holds current + next contracts; alias `BTCUSD_QUARTER` resolves to current |
| Funding | None | No funding producer/sweeps; no funding index or funding fields in position |
| Trading hours | 24/7 until close-only/expiry | Same session model as perp, with expiry status gates |
| Max leverage | 2026 examples: BTC/ETH quarterly **50x**, BNB/XRP/SOL quarterly **20x** (perpetual BTC can be higher; quarterly is policy-capped) | Configurable per contract; tier table caps effective leverage |
| Trading fees | Regular maker **0.020%**, taker **0.050%** (VIP tiers); charged in base coin as `notional_base × rate` | Configurable maker/taker per contract; ledger computes fees, engine order fee rates zero |
| Settlement fee | Same as taker fee for every position settled at delivery | `settlement_fee_rate` defaults to taker fee; charged in base coin on `|contracts| × multiplier / settlement_price` |
| Price bands / limits | `exchangeInfo` filters (e.g., multiplierUp/Down ±5%, marketTakeBound 30%, price protection); per-symbol rules | Reuse perp price-band/order-shape gates; keep limits in spec/control plane |
| Liquidation | Mark-triggered; smart liquidation IOC at bankruptcy price; insurance fund shared by collateral coin across perpetual + delivery; ADL if insurance insufficient; liquidation clearance fee | Adapt perp auction/ADL/backstop; one base-coin insurance pool per delivery cell; configurable liquidation fee |
| Margin mode | Cross or isolated; one-way or hedge | V1 proposes isolated one-way (reuse perp); cross/hedge deferred |

### 2.2 Contract symbols and listing

- Canonical API symbol: `<BASE><QUOTE>_<YYMMDD>`, e.g., `BTCUSD_260327` for 2026-03-27; `pair` is
  `BTCUSD`; `contractType` is `CURRENT_QUARTER` or `NEXT_QUARTER`; `deliveryDate` is a Unix ms
  timestamp.
- UI alias: `BTCUSD_QUARTER` (front/current quarter). The design resolves this alias to the
  current-quarter contract while also exposing the dated symbols.
- `exchangeInfo` fields include `contractSize` (100/10), `quoteAsset` USD, `baseAsset` and
  `marginAsset` base coin, `pricePrecision`/tick, `quantityPrecision`/step, `orderTypes`,
  `timeInForce`, price filters, `liquidationFee`, `marketTakeBound`, `triggerProtect`,
  `requiredMarginPercent`, `maintMarginPercent`.
- After delivery, the expired contract goes offline and a new quarterly contract is generated; the
  next quarter becomes current. Binance's K-line UI rolls the history onto the new dated ticker;
  our V1 can keep canonical dated symbols and a display alias without rewriting historical bars.

### 2.3 Inverse contract formulas

Use a signed contract quantity `q` (positive long, negative short), contract multiplier `M` in USD
per contract, entry price `P` in USD per base coin, and mark/fill/settlement price `S` in USD per
base coin. All `Fixed` arithmetic is checked 18-scale; no wrapping.

```text
base notional        N(q, S) = |q| * M / S                         (base coin)
unrealized PnL       uPnL(q, P, S) = q * M * (1/P - 1/S)           (base coin)
realized on close    realized(closed_signed, P, F)
                       = closed_signed * M * (1/P - 1/F)          (base coin)
fee (trade)          fee = |q_fill| * M / F * fee_rate             (base coin)
settlement fee       fee_settle = |q| * M / S_settle * settlement_fee_rate
```

Sign check: a long (`q > 0`) profits in base coin when `S > P`; a short (`q < 0`) loses when
`S > P` and profits when `S < P`. This is the inverse of a linear contract: the long is effectively
short base coin notional.

**Weighted average entry on an increase.** For linear perps, average entry is
`(q1*P1 + q2*P2)/(q1+q2)`. For inverse contracts the invariant is
`sum(q_i/P_i) = (sum q_i)/P_avg`, so the correct average is a **harmonic / base-notional-weighted
average**:

```text
P_avg = (q_old + q_add) / (q_old/P_old + q_add/P_new)
```

Example: add 1 contract at 10,000 USD and 1 contract at 20,000 USD. `P_avg =
2 / (1/10000 + 1/20000) = 13,333.333...` USD. At mark 15,000, uPnL = `2*100*(1/13333.33 -
1/15000) = 0.0016667 BTC`, matching the sum of the two fill PnLs. A simple arithmetic average would
give 15,000 and zero PnL — wrong.

**Partial close / flip.** Reduce the signed position; realize PnL on the closed quantity using the
signed closed quantity (same sign as the old position); keep the entry price for the remainder. A
flip closes the old side fully at the fill price and opens the residual at the fill price (never
carry the old entry price to the new side).

**Worked Binance example.** 10 BTCUSD quarterly contracts long, `M = 100`, entry `P = 10,104`,
mark `S = 10,175.8`:

```text
uPnL = 10 * 100 * (1/10104 - 1/10175.8) = 0.0006983... BTC  (~0.0007 BTC)
```

At delivery, the same position settling at `S = 10,500` with a 0.05% settlement fee:

```text
gross PnL   = 1000 * (1/10104 - 1/10500) = 0.0037326... BTC
settle fee  = 1000 * 0.0005 / 10500      = 0.0000476... BTC
net         = gross - fee                = 0.0036849... BTC
```

### 2.4 Margin, leverage and liquidation formulas

Binance COIN-M uses tiered leverage with a **tax-bracket maintenance margin**: each tier has a
position-value bracket in base coin, max leverage, maintenance margin rate (MMR) and maintenance
amount (in base coin). The current leverage page shows the tax-bracket structure; 2026 quarterly
listings cap BTC/ETH at 50x and BNB/XRP/SOL at 20x. Representative structure (tiers configurable):

```text
N_base = |q| * M / mark                       (position value in base coin)
tier   = first bracket with N_base <= max_notional_base
IM     = N_base / effective_leverage          (effective = min(requested, tier.max_leverage))
MM     = max(N_base * tier.mmr - tier.maintenance_amount, 0)   (base coin)
equity = margin + uPnL_base                   (base coin; no funding)
health = equity / MM; liquidate when health <= 1 (or mark crosses liquidation price)
```

Example: 10 contracts, `M=100`, mark 10,000 USD, leverage 20x -> `N_base = 0.1 BTC`,
`IM = 0.005 BTC`. At 0.40% MMR with maintenance amount 0, `MM = 0.0004 BTC`. A 0.05% fee buffer is
`0.00005 BTC`, so the placement hold is ~`0.00505 BTC` (Binance additionally includes open loss for
existing positions; see the V1 scope note in the design doc).

**Liquidation price (isolated, no funding, maintenance amount `A` in base coin):**

```text
long  (q > 0): S_liq = qM * (1 + mmr) / (margin + qM/P + A)
short (q < 0): S_liq = qM * (1 - mmr) / (qM/P - margin - A)
```

where `qM = |q| * M`, and `P` is the entry price. If `margin <= 0`, use `S_liq = P` (immediately
liquidatable) for both sides. For a short, if `qM/P - margin - A <= 0`, price rises cannot exhaust
the margin; the design uses `liquidation_price = 0` as the "not liquidatable by price" sentinel and
excludes it from the price-ordered liquidation ladder (while health checks still run).

**Bankruptcy price (equity = 0):**

```text
long:  S_bank = qM / (margin + qM/P)
short: S_bank = qM / (qM/P - margin)
```

A liquidation fill at a price better than bankruptcy leaves a surplus for the insurance pool; a
worse fill creates a shortfall absorbed by insurance, ADL margin clawback and (as a final fallback)
pro-rata socialized loss, matching the perp waterfall. The liquidation clearance fee is in base
coin: `|close_contracts| * M / fill_price * liquidation_fee_rate`.

**Maintenance-margin example (tax bracket):** tier 2 bracket `5 < N_base <= 10 BTC`, MMR 0.50%,
maintenance amount 0.005 BTC; at `N_base = 6 BTC`, `MM = 6*0.005 - 0.005 = 0.025 BTC`.

### 2.5 Mark price and index

Binance COIN-M uses an aggregate **Price Index** from major spot exchanges (for COIN-M, BTC/USD
sources such as Bitstamp, Coinbase, Kraken, Binance, OKX, etc.; the exact source list is per
contract) and a moving-average basis:

```text
index  = trimmed/median aggregate of venue index prices (with staleness/outlier guards)
mid    = (best_bid_1 + best_ask_1) / 2
basis  = mid - index
MA30   = simple moving average of basis sampled every second over the last 30 seconds
mark   = index + MA30                    before the final 30 minutes
```

On the delivery date, when time to delivery is **> 30 minutes**, the same formula applies. When
time to delivery is **<= 30 minutes** (07:30:00–07:59:59 UTC for an 08:00 UTC expiry), Binance's
mark price is the **average of the Price Index every second from 07:30:00 to 07:59:59 UTC** (the
running settlement-window average; before 08:00 it is the running average of samples collected so
far in the window and converges to the final mean). At 08:00 UTC the delivery settlement price is
the arithmetic mean of the index every second over 07:30:00–08:00:00 UTC (1,800 samples).

Design consequences:

- Delivery mark uses a **30-second simple moving average** of basis (not the perpetual EMA basis
  and not the funding-time reference P2).
- Delivery mark converges to the settlement price during the final 30 minutes; the mark and
  settlement reference share the same index window.
- Our existing `perp-mark` already has venue aggregation, outlier/quorum/staleness guards, NATS
  publication and HTTP reads; the delivery service will borrow that structure and add the
  delivery formula plus a 30-minute/1,800-sample settlement window accumulator.

### 2.6 Delivery and settlement lifecycle

| Phase | Binance rule | Design mapping |
|---|---|---|
| Listing | Quarterly contract listed; current + next quarter | `DeliveryContractSpec` + engine `TradingSymbol` + `DeliveryLedgerService.spec.contracts` |
| Trading | 24/7 | Contract status `Trading`; risk-increasing orders allowed |
| Close-only | From **10 minutes before delivery** (07:50 UTC for 08:00 expiry), only close/reduce-only orders; no new positions | Status `CloseOnly`; BFF/ledger reject non-reduce-only placements; cancels/reductions allowed |
| Expiry halt | At delivery time; open positions are closed at settlement price | Status `ExpiryHalt`; cancel all working orders, bounded cancel grace, force-expire stale orders |
| Settlement | Expired positions closed at settlement price; all unrealized PnL becomes realized; settlement fee deducted; brief 5–10 s pause | Status `Settling`; immutable `DeliverySettlement` price record; paged `SettleDeliveryBatch` closes positions at settlement price with inverse PnL and settlement fee |
| Settled / delisted | Expired contract offline; new quarterly contract listed | Status `Settled` → `Delisted`; positions removed, settlement history retained, new next-quarter contract generated |

Binance's delivery process:

1. At expiry, all open positions are closed at the settlement price (cash settlement in the base
   asset; no physical delivery).
2. Close-only is enforced for the last 10 minutes.
3. Unrealized PnL is calculated at delivery and converted to realized PnL; the settlement fee is
   charged at the taker rate and included in realized PnL:
   `Realized PnL = position_size * multiplier * (1/entry - 1/settlement) - position_size * multiplier * settlement_fee / settlement_price`
   (with the sign of the position; our signed `q` formula handles long/short uniformly).
4. The result is reflected in the account balance; the expired contract goes offline and a new
   quarterly contract is listed after delivery.
5. In extreme market conditions Binance may postpone delivery/settlement; our design supports a
   configurable settlement delay/postponement and fails closed if the settlement window is
   unavailable or unhealthy.

### 2.7 Liquidation, insurance and ADL

Binance COIN-M's risk model is close to the perp model already implemented here:

- Liquidation is triggered when collateral/equity falls below maintenance margin, using **Mark
  Price** (not last price) for PnL/liquidation.
- "Smart Liquidation" first submits one or more IOC orders to reduce the position; if the position
  remains undercollateralized or the IOC is unfilled, the remaining position becomes bankrupt and is
  taken over by the insurance fund up to capacity, otherwise the engine ADLs opposing profitable
  positions by leverage/PnL ranking at the bankruptcy price.
- All coin-margined contracts using the same collateral asset share one insurance fund on Binance
  (perpetual + delivery). Our V1 delivery cell has one base-coin insurance pool per cell (shared by
  its current/next contracts); unifying with a future coin-margined perp is a Phase 2 extension.
- Liquidation clearance fee is charged in base coin; ADL closes profitable positions at the
  bankruptcy price with no trading fee for the ADL counterparty (Binance rule; our perp design
  models the counterparty at the bankruptcy price and settles the liquidated trader at current
  equity).

The existing perp `StartLiquidationAuction` + engine-order ADL counterparties + insurance backstop
+ `perp-liquidator` worker are the direct template; only the inverse math (notional, PnL, margin,
liquidation/bankruptcy price, fee in base coin, base-notional socialized-loss weighting) changes.
The liquidator should stop creating new liquidation orders once the contract enters `ExpiryHalt`
(settlement owns all remaining positions).

### 2.8 Order types and API surface

Binance COIN-M delivery supports limit, market, stop/stop-market, take-profit/take-profit-market,
trailing-stop, reduce-only, post-only/GTX/time-in-force, amend/cancel and position/account reads
through `/dapi/v1` REST and WebSocket streams (`<symbol>@markPrice`, `<pair>@indexPrice`, depth,
trade, kline, user data). The UI page `BTCUSD_QUARTER` shows price, index, 24h high/low/volume,
open interest, time-to-delivery, mark/index, and contract selector.

Our V1 delivery scope mirrors the **perp V1 order path** rather than implementing every Binance
order type at once:

- Engine limit/market orders in contracts, GTC/IOC/FOK; reduce-only; cancel/amend; mark-price
  TP/SL conditionals (reuse perp conditional path).
- Stops/trailing/pegged/iceberg/mass-quote/GTX are deferred to a later phase (engine already
  supports stops/trailing/iceberg; enabling them needs sequence-binding work in the ingestor, as
  noted in the perp design).
- Native `/delivery/v1` REST/WS first; a Binance COIN-M-compatible `/dapi/v1` subset is a later
  adapter, following the options `/eapi/v1` precedent.

## 3. Comparison with existing Matchengine perpetual and options implementations

### 3.1 Side-by-side product/implementation comparison

| Dimension | Perpetual (existing) | Options (existing) | Delivery futures (proposed) |
|---|---|---|---|
| Contract type | Linear USDT-margined perpetual, base quantity, no multiplier | European cash-settled option, 100-share multiplier, QQQ/USD reference | Inverse coin-margined dated futures, USD quote, contract multiplier 100/10 USD |
| Collateral / settlement asset | USDT | USD/USDT (quote) | Base coin (BTC/ETH/etc.) |
| Expiry | None | Per-contract expiry, daily/next-date rotation | Quarterly, last Friday Mar/Jun/Sep/Dec 08:00 UTC; current + next quarter |
| Funding | 8h/1/2/4h clamped funding sweeps | None | None |
| Mark | Three-reference median: index+EMA basis, funding-time basis, contract ref | Off-ledger Black-Scholes/IV/Greeks + stress checkpoint | Index + 30s SMA basis; running index average in final 30 min |
| Position accounting | Signed base quantity; quote PnL; isolated USDT margin; funding index | Signed contracts; premium; stress IM/MM; quote PnL | Signed contracts; inverse base-coin PnL; base-coin isolated margin; no funding |
| Risk/liquidation | Mark-triggered partial-first auction, engine-order ADL, insurance backstop, socialized loss | Stress health → forced close; insurance/shortfall | Inverse liquidation price/bankruptcy, adapted auction/ADL/backstop/insurance; settlement shortfall |
| Expiry/settlement | None | Close-only → halt/cancel → source-quorum price → paged `SettleExpiryBatch` (intrinsic) → delist | Close-only T-10m → halt/cancel → 1,800-sample window average → paged `SettleDeliveryBatch` (inverse PnL + settlement fee) → delist/rollover |
| Engine | One single-symbol engine per market, shared match engine | One single-symbol engine per contract, packed supervisor shard | One single-symbol engine per contract, packed supervisor shard (or dedicated) |
| Ledger cell | One `PerpLedgerService` cell with multiple markets | One `OptionLedgerService` per underlying with many contracts | One `DeliveryLedgerService` per collateral coin with current/next contracts |
| State/snapshot | Wire v8 / snapshot v9; perp state; linear math; funding | Wire v3 / snapshot v5; COW state; option contracts; expiry records | Proposed wire v1 / snapshot v1 (`MRDLVSNAP`); perp-derived state + inverse math + contract status/settlement |
| Workers | dispatcher, ingestor, bridge, mark, funding, liquidator (separate deployments) | supervisor pod: dispatcher, ingestor, bridge, expiry, risk, pricer | supervisor pod: dispatcher, ingestor, bridge, mark, expiry, liquidator; no funding/pricer |
| BFF | `Product::Perpetual` target; `perp_flow.rs`; `/api/v1` perp routes | `Product::Options`; `options_flow.rs`; `/options/v1` + `/eapi/v1` | `Product::Delivery`; `delivery_flow.rs`; `/delivery/v1` (+ optional `/dapi/v1` later) |
| Control plane | `PerpLedgerService` + `PerpMarket` + `perp-mark` per market | `OptionUnderlying`/`OptionExpiry`/`OptionSeries`/`OptionsRiskPolicy`/`OptionLedgerService` + listing planner | `DeliveryLedgerService` (embedded contracts + listing policy) + existing `TradingSymbol`/engine/MarketDataRegistration/LiveContract |
| Market data | Engine feed + `perp-mark` NATS/HTTP mark source | Engine feed + `options-pricer` NATS/HTTP chain/mark | Engine feed + `delivery-mark` NATS/HTTP mark + settlement-window read |
| Terminal | Perp workspace with mark/funding/TP-SL | Chain-first options workspace | Reuse perp workspace + expiry/contract selector, basis/APR, delivery countdown, settlement history |

### 3.2 What to borrow from perpetual

Directly reusable patterns/source:

- **Ledger architecture:** separate Raft group, collateral accounts/holds, idempotent bridge table,
  outbox with replicated claim/lease, dispatcher as sole engine writer, ordered ingestor with
  persisted cursors, D21 multi-target router/posting model, reduce-only reservation index, risk
  index/liquidation ladder, ADL/backstop auction, read budget/paged reads, status/console/metrics,
  snapshot/wire versioning, CLI.
- **Risk/liquidation:** mark-triggered liquidation decision validation (mark epoch, position
  sequence, health/band), partial-first sizing, bankruptcy price, engine-order ADL counterparties,
  insurance backstop, shortfall waterfall, price-band sweep of resting orders, mark checkpoint as
  coarse observation only.
- **Workers/control plane:** `perp-dispatcher`/`perp-ingestor`/`perp-bridge`/`perp-mark`/
  `perp-liquidator` structure, `PerpLedgerService` renderer (StatefulSet/Services/PDB/
  NetworkPolicy/bootstrap ConfigMap/worker deployments), `OrderSystem` perp target flow.
- **Engine:** the match engine is unchanged; inverse delivery is a ledger accounting/margin change,
  not a matching change. Engine order volume is contracts, price is USD, engine fee rates are zero
  and the ledger computes base-coin fees (same pattern as perp/options ledger).

### 3.3 What to borrow from options

Directly reusable patterns/source:

- **Expiry lifecycle:** `ContractStatus` state machine (`Listed → Trading → CloseOnly →
  ExpiryHalt → Settling → Settled → Delisted`), close-only cutoff, halt/cancel with grace and
  force-expire, immutable settlement record, paged idempotent settlement cursor, delist/retention.
- **Expiry worker:** `options-expiry` phase driver (`ExpiryWorker`/`ExpiryWorkerSet`), settlement
  source adapters (`Static`/`File`/`Http`), `SourceSample`/`quorum_price`, evidence string, and
  batched config file (`expiry-0.json`).
- **Worker supervisor:** `options-worker-supervisor` child list/config reload, batched children,
  start/stop rollout batching, bounded restart backoff, `/health`/`/ready`/`/processes`.
- **Listing/rollover:** options daily-expiry planner pattern (deterministic IDs, operator Lease,
  zero-restart pickup via mounted config files/targets, `LiveContract`/`MarketDataRegistration`,
  retire/archive), adapted from daily strikes to quarterly contracts.
- **Engine grouping:** options packed supervisor family shard (one 3-pod shard, one single-symbol
  child per contract per pod) — ideal for delivery's 2 live contracts per coin; dedicated shard
  fallback for hot contracts.
- **Market data/UI:** `LiveContract`/`MarketDataRegistration` discovery, NATS/HTTP mark source with
  fallback, contract metadata/expiry phases, chain/contract selector patterns.

### 3.4 What must be new or adapted (not borrowed blindly)

- **Inverse math:** linear perp formulas (`mark*q`, `(mark-entry)*q`, quote fees, linear IM/MM/
  liquidation/bankruptcy) must be replaced with inverse notional/PnL/harmonic entry/fees/margin/
  liquidation/bankruptcy in base coin. Options math is also different (premium/intrinsic/stress).
- **Base-coin collateral/accounting:** all balances, holds, fees, realized PnL, insurance and
  shortfall are in the base asset; bridge moves BTC/ETH/etc., not USDT/USD.
- **Contract expiry/settlement:** perp has no expiry; options settlement is intrinsic cash value
  per contract, while delivery settlement is inverse PnL + settlement fee at a 30-minute index
  average. Borrow the options phase/paging/idempotency, not its settlement math.
- **Mark/settlement window:** perp mark has EMA basis and funding reference; delivery mark uses
  SMA30 basis and running index average in the final 30 minutes, with a 1,800-sample settlement
  accumulator. Options pricer is Black-Scholes; not applicable.
- **No funding:** remove funding state, commands, sweeps, funding worker, funding fields from
  positions/snapshots, and funding-time mark reference.
- **Control plane:** new `DeliveryLedgerService` CRD/renderer/model/API/GUI/backup/billboard; do not
  overload `PerpLedgerService` (no expiry/status/listing fields) or `OptionLedgerService` (options
  chain/risk policy/pricer semantics). CRD count/docs (`check-docs.py`, READMEs, AGENTS) must be
  updated when implemented.
- **BFF/API:** `Product::Delivery` target, inverse margin/hold quote, contract status/close-only
  gates, expiry/settlement reads; perp BFF flow is linear and USDT-specific.
- **Terminal/market data:** delivery contract metadata, expiry countdown, basis/APR, settlement
  window/status, delivery alias `BTCUSD_QUARTER`.

### 3.5 Reuse verdict

Delivery futures are **much closer to perpetual than to options** in matching, position/margin,
liquidation and outbox flow, but they need the **options expiry/listing/supervisor patterns** for
the dated lifecycle. The recommended split is therefore:

- **Base the new `delivery_ledger` on a copy/adaptation of `perp_ledger`** (state, outbox,
  dispatcher, ingestor/router, bridge, mark, liquidation, API/CLI/status), changing the math to
  inverse/base-coin and adding contract status + settlement.
- **Borrow options' expiry worker, settlement phase/paging, worker supervisor, packed engine
  grouping and listing planner** for the dated lifecycle.
- **Reuse shared platform crates unchanged** (`shared/ledger-kit`, `shared/service`, `match_engine`,
  order-system shared infra, market-data discovery, control-plane operator lease/render/status).
