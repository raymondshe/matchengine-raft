# Options trading system — survey, feature inventory and design principles

> **Status (2026-12-16): research input and survey summary; superseded by the implemented V1.**
> The component architecture, data contracts and acceptance gates are owned by
> [`OPTIONS_SYSTEM_DESIGN.md`](./OPTIONS_SYSTEM_DESIGN.md); the current implementation contract is
> [`options_ledger/README.md`](../../options_ledger/README.md), [`options/README.md`](./README.md)
> and [`AGENTS.md`](../../AGENTS.md). This document was the 2026-12-08 market/feature survey and
> planning input. It is condensed to the survey findings, design principles, reuse map, decisions
> O1–O12 and historical phased plan (with current status) so the reasoning is not lost.

**Scope:** a centralized, exchange-operated options market on the existing matching-engine,
spot-ledger, perpetual-ledger, market-data, BFF, terminal and Kubernetes control-plane stack — not
a retail brokerage, portfolio tracker or on-chain options AMM.

**Method:** public venue documentation plus repository design/implementation docs. Venue parameters
change; re-validate before using any number as a product rule.

**Related:** [`SHARED_COMPONENTS.md`](../SHARED_COMPONENTS.md),
[`OPTIONS_SYSTEM_DESIGN.md`](./OPTIONS_SYSTEM_DESIGN.md),
[`OPTIONS_ENGINE_GROUPING.md`](./OPTIONS_ENGINE_GROUPING.md),
[`OPTIONS_MARGIN_AND_LEVERAGE.md`](./OPTIONS_MARGIN_AND_LEVERAGE.md),
[`OPTIONS_BINANCE_API.md`](./OPTIONS_BINANCE_API.md),
[`OPTIONS_WEBSOCKETS.md`](./OPTIONS_WEBSOCKETS.md),
[`OPTIONS_TRADING_UI.md`](./OPTIONS_TRADING_UI.md),
[`OPTIONS_DAILY_EXPIRY.md`](./OPTIONS_DAILY_EXPIRY.md),
[`PERPETUAL_DESIGN.md`](../perp/PERPETUAL_DESIGN.md),
[`PERPETUAL_INDUSTRY_NOTES.md`](../perp/PERPETUAL_INDUSTRY_NOTES.md),
[`ORDER_TYPES_V11.md`](../ORDER_TYPES_V11.md), [`MATCH_RESULTS.md`](../MATCH_RESULTS.md),
[`MARKET_DATA_DISCOVERY.md`](../MARKET_DATA_DISCOVERY.md),
[`CONTRACT_BILLBOARD.md`](../CONTRACT_BILLBOARD.md).

## 1. Executive summary (as surveyed)

Options differ from spot/perp in structural ways: nonlinear payoff (delta/gamma/vega/theta/rho),
per-contract expiry/strike/right/exercise/settlement style, model/surface marks instead of last
trade, first-class expiry/exercise/assignment/settlement operations, stress-based short-option
margin, a chain of many expiries/strikes, and multi-leg/RFQ/block/auction market structure at scale.

The platform already had most infrastructure: deterministic matching/order-book primitives, exact
18-decimal money and a replicated event log, an asset ledger with holds/outbox/dispatcher/ingestor/
settlement, a separate perp ledger with positions/margin/risk/mark/conditional/liquidation/
insurance patterns, off-ledger mark/risk workers, NATS/Aeron market data, ledger-only entry, the
control plane, terminal, backup/restore, HA and bounded read paths.

**Recommended and subsequently adopted first product shape:** European, cash-settled, single-leg
options on one liquid ETF/fiat underlying, with **QQQ/USD** as the reference example (100-share
multiplier, USD quote). A contract-family supervisor reuses the existing supervisor mode to pack
one existing single-symbol engine per contract into 3-pod family shards. A separate options ledger
owns contracts, USD collateral/positions, premium/stress margin, intents/outbox, deterministic
expiry settlement and bridge transfers; an off-ledger pricer produces marks/IV/Greeks; an expiry/
risk worker drives lifecycle and forced close; chain-aware market data/BFF/terminal/control-plane
CRDs complete the stack. Multi-book engine grouping, American exercise, physical delivery,
combos/RFQ/auctions and portfolio margin across products were deferred.

## 2. Market survey (condensed)

| Venue / class | Contract style | Exercise / settlement | Margin / risk | Execution / notable features | Implication |
|---|---|---|---|---|---|
| Deribit (crypto) | European, cash-settled; BTC/ETH, linear USDC | Auto-exercise ITM at expiry; venue expiry price | Standard + portfolio margin; scenario stress | CLOB, IV-priced limits, combos, RFQ/block | Best crypto V1 reference: European cash, IV orders, portfolio later |
| Binance Options (crypto) | European, USDT cash-settled; contract unit/strike interval rules | Auto-exercise ITM; exercise fee | Options account + portfolio margin for eligible users | CLOB, RFQ/block, STP, listing rules | Confirms USDT premium/settlement and RFQ later |
| OKX Options (crypto) | European; coin-settled BTC/ETH; stablecoin margin in portfolio/cross | Cash-settled ITM; auto-exercise | Cross, isolated, portfolio; multi-currency collateral | CLOB, RFQ, portfolio, Greeks/risk views | Settlement/collateral assets must be separate fields, not hardcoded USDT |
| Bybit Options (crypto) | European, USDC-settled; UTA/portfolio | Auto-exercise; cash | UTA/portfolio; risk limits | CLOB, RFQ, chain/strategy tools | USDC first-class asset; chain UI matters |
| Cboe (US listed) | Equity/index; American equity, European index | OCC exercise/assignment; physical or cash | Reg T / portfolio | Complex book up to 16 legs, complex auctions | End-state complex books/auctions are separate services |
| CME (options on futures) | American options on futures | Exercise into future; clearing members | SPAN scenario margin/offsets; blocks | Central book + blocks | Long-term margin target is scenario/portfolio |
| IBKR (broker) | US/international, American/European | Instructions; broker/clearing handling | Reg T / portfolio | 100+ order types, combos/spreads, strategy builders | BFF/terminal must represent multi-leg without faking one engine order |

**What leaders converge on:** European cash settlement dominates crypto; ITM auto-exercise is the
default; mark/IV are separate from execution; short options need stress margin (portfolio/SPAN
later); RFQ/block/combo is normal at scale; expiry is an operation; the chain is a data product;
risk/clearing is separate from matching; hundreds of series with few liquid; cross-product margin is
the mature end-state.

**What not to copy:** fully on-chain AMM/book; one insurance fund per series at scale; last-trade
marks/liquidation triggers; full-chain JSON on every poll; American/physical first; portfolio margin
on the fill hot path.

## 3. Feature inventory (priorities relative to V1)

- **Contract/reference:** underlying identity, UTC expiry/settlement cutoff, exact decimal strike/
  tick, call/put, immutable contract terms after listing, contract multiplier/quote asset, exercise
  and settlement style, listing/close-only/halt/settled/delisted lifecycle, fee/margin policy
  fields, deterministic contract ids/listing calendar.
- **Trading/order entry:** single-leg CLOB limit/market with TIF/post-only/STP/price bands/position
  and exercise limits; ledger-only premium/IM reservation; IOC/FOK/GTD where applicable; cancel/
  amend; reduce-only/close; later combos/RFQ/blocks/auctions.
- **Pricing/mark/market data:** underlying/index/forward inputs, Black-Scholes/Black-76 IV solver,
  per-expiry/right surface, marks/Greeks, source/freshness/deviation guards, chain snapshots,
  per-contract BBO/trades/OI, underlying optionMarkPrice/!index@arr/!optionSymbol/optionTicker/
  optionOpenInterest streams, dynamic discovery for new contracts, bounded/paginated chain reads.
- **Positions/premium/settlement:** signed positions, cost basis, premium paid/reserved, mark-to-
  market, exercise/settlement records, zero-sum postings, fees.
- **Margin/risk:** stress IM/MM, 5× standard / 8× market-maker caps, cash-secured puts (later/
  policy), account health, close-only/liquidation/backstop/insurance/shortfall, limits/Greeks,
  portfolio/SPAN later.
- **Lifecycle/ops:** cutoff/close-only → expiry halt → cancel working orders → settlement-price
  record (source quorum) → ITM auto-exercise/cash settlement → delisting/read-model tombstone,
  all idempotent/restart-safe; backups/DR, metrics/alerts, audit/reconciliation.
- **APIs/UI:** native `/options/v1`, Binance-compatible signed `/eapi/v1`, public/private WS
  (`/market`/`/public`/`/private` aliases and listen-key streams), chain-first terminal, mobile.
- **Explicitly later/not V1:** American exercise/physical delivery, multi-leg combos/RFQ/auctions,
  portfolio/SPAN margin/cross-product offsets, multi-book engine grouping, multi-underlying/options
  on futures, on-chain mechanics.

## 4. Design principles (retained)

1. Matching matches; it does not own money, positions, marks or exercise. Keep the engine
   collateral-free and deterministic.
2. The options ledger is authoritative for premium, collateral, positions, exercise and settlement;
   a fill and its accounting are one atomic ledger entry.
3. Use a separate options ledger with its own wire/snapshot release train; do not extend the spot or
   perp ledger schema.
4. One contract, one unchanged engine; a family is a management grouping packed via supervisor mode.
   Multi-book is deferred until packing is outgrown.
5. Contract lifecycle is a deterministic replicated state machine; workers record evidence and
   sequence; apply never reads a wall clock/live mark.
6. Execution price and mark are distinct; marks come from the surface with guards; PnL/margin/
   exercise use recorded marks/settlement, never the last trade.
7. Analytics may use floats off-ledger; money is exact `Fixed`/canonical decimal; store scaled
   decimals/evidence for decisions, never `f64` in replicated state.
8. Expiry is a batch/clearing operation: stop trading, cancel orders, freeze, determine settlement,
   exercise/settle, fees, release collateral, delist — idempotent steps.
9. Risk is portfolio-aware eventually but staged: long premium paid in full; short options get
   conservative stress margin/limits; portfolio/SPAN/cross offsets come later via an aggregator.
10. Complex orders are separate; never encode combos/RFQ/auctions as fake single-leg orders.
11. Reads are bounded/paginated (e.g. windowed chain); never clone a full chain/book into a poll.
12. Ledger-only entry, outbox dispatcher, ordered ingestor — no second writer.
13. Exact event order/replay: `(log_index, ordinal)` and idempotent keys; settlement/exercise
    replay without recomputing a live mark.
14. Separate reference data (immutable terms) from risk state (positions/decisions) and
    observations (vol/marks); do not stream the vol surface into the ledger tick path.
15. Safety gates are first-class: price bands, stale mark/underlying guards, halts, cutoffs, order/
    position/exercise limits, STP, mass cancel, kill switch.
16. HA, backup, observability and security are product requirements from day one.
17. Product complexity is earned by tests: American/physical/portfolio/combos each need
    conformance, expiry, failure and replay tests before exposure.

## 5. Architecture options and recommendation (adopted and implemented)

- **Ledger:** separate `options_ledger` (not spot/perp extension), owning contracts, collateral,
  positions, risk decisions and settlement; spot USD enters through the idempotent bridge. Result:
  landed (`wire/snapshot v3`).
- **Engine mapping:** one unchanged engine/Raft group per contract, managed by a family supervisor
  that reuses the existing supervisor mode in 3-pod shards (one engine child per contract per pod;
  `processes.json` add/remove; dedicated shards for hot/single contracts). Multi-book deferred
  ([grouping note](./OPTIONS_ENGINE_GROUPING.md)); landed S1–S5.
- **Pricing/mark:** off-ledger `options-pricer` computes IVs/surface/mark/Greeks/checkpoints and
  publishes a latest-value NATS/HTTP view; only decisions/checkpoints reach the ledger.
- **Expiry/exercise/settlement worker:** leader-elected worker drives cutoff/close-only → halt/cancel
  → settlement-price observation/record → ITM auto-exercise → cash settlement → fees/collateral
  release/position close → delist/read-model status; each step idempotent, worker retries and the
  ledger is authority. Landed as `options-expiry`/`options-risk`.
- **Multi-leg/RFQ/blocks:** out of the single-leg matcher; later combo service submits atomic
  ledger batches only within the same clearing cell, else exposes/rejects leg risk; auctions are a
  separate workflow.
- **V1 topology:** shared order BFF → options ledger (`PlaceOptionIntent`/cancel/amend + outbox) →
  `options-dispatcher` (sole engine writer) → family supervisor shard (one engine/Raft group per
  contract); `options-ingestor` applies ordered fills/lifecycle; supervisor registers contracts
  with market data; pricer/vol surface publishes marks/Greeks to market data/terminal; expiry/risk
  workers submit ledger decisions; control plane manages `OptionUnderlying`/`OptionExpiry`/
  `OptionSeries`/`OptionsRiskPolicy`/`OptionLedgerService`/`LiveContract`.

## 6. Reuse map (decisions)

**Reused directly/small extension:** `Fixed`/asset/fee enums; `match_engine` order book/WAL/
snapshot/gRPC/read policy; `ledger` accounts/holds/outbox/dispatch/ingest patterns; `perp_ledger`
outbox/lease/batch/ingest/router, mark decision/checkpoint pattern, insurance/shortfall machinery,
chunked sweep pattern, conditional/TP-SL worker pattern; `perp-bridge` idempotent transfer pattern;
`market_data_system` NATS/Aeron/TDengine/WS with discovery and option streams; `order_system` BFF
multi-target/202 handoff/positions; `trading_terminal` chart/book/ticket/chain; `k8s_control_plane`
CRDs/operator/renderer/rollouts/backups; bounded-read discipline; backup/HA/observability.

**Significant adaptation:** keep one unchanged engine process per contract packed by the existing
supervisor (not multi-book); new options positions/cost/PnL/risk (not linear perp math); vol surface/
scenario risk (not linear mark/liquidation); versioned option stream/chain schema; per-user/per-
expiry/chain read models instead of full-book clones; contract-family CRDs/lifecycle.

**New components (landed):** options contract registry/listing, pricing/volatility service,
options ledger, expiry/exercise/settlement worker, options margin/risk engine + liquidation
decision worker, combo/RFQ/auction service (still deferred), market-data discovery registry (shared
#47), chain read model, chain terminal UI.

**Do not reuse:** perp funding; linear perp PnL/liquidation math; multi-book engine for V1;
full-book/full-chain reads; `f64` in replicated state; spot/perp ledger schema for options; on-chain
AMM mechanics.

## 7. Data model and lifecycle (survey sketch)

- **Contract terms:** immutable after listing — target/symbol/underlying/quote/settlement assets,
  multiplier (100 QQQ), strike, call/put, European exercise, cash settlement, expiry/last-trade/
  settlement timestamps, tick/lot/min/max/position/exercise caps, price band, max leverage, fee
  rates, insurance pool. (Implemented as `OptionContractSpec`; one contract per engine target.)
- **Replicated state:** contracts, USD collateral accounts/holds, signed positions/cost basis, risk
  policy/checkpoint/marks, orders/intents/outbox, bridge transfers, settlement/exercise/liquidation
  decision records, target phase/status; bounded retention caps and archive of pruned terminal rows.
  (Current exact fields/versions are in `options_ledger/README.md`.)
- **Read models/off-ledger:** pricer chain/surface/mark view, mark/IV/Greeks streams, chain snapshots,
  public/private WS, manager `LiveContract` billboard (terms, grouping, phase, settlement/tombstone),
  metrics/alerts.
- **Lifecycle states:** listing/trading → close-only → expiry halt → settling → settled → delisted;
  target close-only/settling blocks new risk; last-trade cutoff blocks new risk; `openTs` gates
  listing; retention tombstones then deletes read models without touching ledger history.
- **Expiry/cash settlement (V1):** European cash-settled ITM auto-exercise; settlement price from
  source quorum with published evidence; exact intrinsic cash postings, fees, collateral release;
  failure/retry/restart idempotency; American/physical later.
- **Margin/risk:** stress IM/MM + leverage caps + cash-secured/margin policy in
  `OPTIONS_MARGIN_AND_LEVERAGE.md`; portfolio margin later. Long pays premium full; shorts hold
  stress IM, never premium; health/liquidation/backstop/insurance waterfall; options-specific risk
  controls (limits, stale mark/underlying, price bands, halt/kill). The V1 implementation uses
  stress IM/MM with 5×/8× caps and policy limits; cash-secured/portfolio modes beyond actual code
  remain later policy slices.

## 10. Open decisions for the planning round (O1–O12)

| ID | Decision | Recommendation / outcome |
|---|---|---|
| O1 | Ledger authority | Separate `options_ledger`; bridge collateral; portfolio aggregator later — **landed** |
| O2 | V1 exercise/settlement | European cash-settled — **landed** (American/physical later) |
| O3 | Engine grouping | Reuse supervisor mode, one existing engine per contract in 3-pod family shards; multi-book deferred — **landed S1–S5** |
| O4 | V1 underlying universe | One liquid ETF/fiat first (QQQ/USD reference); crypto same model — **landed reference/quickstart** |
| O5 | Premium/collateral assets | Quote asset explicit (USD QQQ, USDT crypto), no hardcoded stablecoin — **landed** |
| O6 | Pricing model | European Black-Scholes/Black-76 with configurable surface — **landed in `options-pricer`** |
| O7 | Settlement price | Quorum median + published window/fallback — **landed in expiry worker** |
| O8 | Margin | Stress IM/MM + leverage caps (5×/8×) + cash-secured puts; portfolio later — **stress/leverage landed; portfolio/cash-secured policy slices later** |
| O9 | Complex orders | CLOB first; RFQ/combos/auctions separate phase — **CLOB landed; complex deferred** |
| O10 | Ledger sharding | One per underlying; user-range cells later — **one per underlying landed; user-range deferred** |
| O11 | Market-maker program | Design limits/protections first; obligations later — **market-maker leverage cap/limits landed; obligations later** |
| O12 | Cross-product margin | Aggregator reading existing ledgers; no hot-path unification — **deferred (same as perp D19)** |

Also open/decide at business level: regulatory jurisdiction/eligibility, listing/delisting
authority, settlement-price disputes, fee/rebate schedule, data retention, exercise notices and
futures/equity options scope later.

## 11. Phased plan (historical plan; current status)

- **Phase 0** contract model/reference data — **landed** (bootstrap contracts, immutable spec,
  validation, ledger snapshot/replay).
- **Phase 1** contract-family supervisor — **landed** (supervisor packing, IDs/ports/data dirs,
  init/ConfigureSymbol, registration/ready, SIGTERM, no engine code change).
- **Phase 2** options ledger and premium/positions — **landed** (intents, premium/IM holds,
  positions, fees, outbox/dispatcher/ingestor, exact zero-sum, restart/idempotency).
- **Phase 3** pricing/mark/chain/market data — **landed** (pricer, surface/checkpoint, dynamic
  discovery D0–D4, stream/chain bounded reads, stale/outlier guards, add/retire without rollout).
- **Phase 4** expiry/cash settlement — **landed** (cutoff/halt/cancel, settlement record, auto-
  exercise, cash postings, delisting/retention, restart-safe, no double settlement).
- **Phase 5** margin/leverage/limits/risk — **landed core** (stress IM/MM, caps, account health,
  close-only/liquidation/backstop/insurance/shortfall, expiry pin/shortfall, risk replay/zero-sum;
  portfolio/SPAN/cash-secured refinements and #57 1M-position acceptance rerun remain).
- **Phase 6** BFF/terminal/control plane — **landed** (native `/options/v1`, `/eapi/v1`, WS
  public/private, chain terminal + strategy/IV UI, CRDs/operator/rollouts/backups/alerts,
  listing/expiry lifecycle).
- **Phase 7** portfolio/complex flow — **deferred** (portfolio aggregator, RFQ/blocks/combos/
  auctions, American/physical if required; acceptance requires atomic multi-leg settlement,
  cross-product offset, assignment/physical drill, auction surveillance).

## 12. Risks and questions (retained)

Liquidity/thin strikes and market-maker obligations; underlying index quality/quorum/manipulation/
fallback/settlement window; short-option tail risk/close-out liquidity/clearing capital/insurance;
expiry congestion (mass cancel, batch settlement, rate limits, worker sharding); chain scale
(underlyings × expiries × strikes, retention, paging, read conflation); corporate actions/adjusted
contracts; regulation/licensing/position limits/reporting; complex-order atomicity across engines/
ledgers; collateral reuse authority; settlement-price disputes/corrected settlement/compensating
entries. Current open work is tracked in `TODO.md` (notably #57 1M-position acceptance, deferred
complex flow, compliance/user-management work).

## 13. Sources

Repository: [`SHARED_COMPONENTS.md`](../SHARED_COMPONENTS.md),
[`PERPETUAL_DESIGN.md`](../perp/PERPETUAL_DESIGN.md),
[`PERPETUAL_INDUSTRY_NOTES.md`](../perp/PERPETUAL_INDUSTRY_NOTES.md),
[`PERPETUAL_SCALE_AUDIT.md`](../perp/PERPETUAL_SCALE_AUDIT.md),
[`ORDER_TYPES_V11.md`](../ORDER_TYPES_V11.md),
[`LIQUIDATION_AND_FUNDING.md`](../perp/LIQUIDATION_AND_FUNDING.md),
[`MARK_PRICE.md`](../perp/MARK_PRICE.md), [`MATCH_RESULTS.md`](../MATCH_RESULTS.md),
[`PERFORMANCE.md`](../PERFORMANCE.md), [`API.md`](../API.md),
[`DEMO_ORDER_SYSTEM.md`](../DEMO_ORDER_SYSTEM.md),
[`KUBERNETES_CONTROL_PLANE.md`](../KUBERNETES_CONTROL_PLANE.md).

Public venue references used as design inputs (parameters must be re-validated before listing):
Deribit settlement/IV/linear USDC docs; Binance Options introduction/RFQ FAQ; OKX options intro/API;
Bybit options/RFQ/FAQ; Cboe complex orders/auctions; CME options exercise/assignment/margin/block
docs; IBKR order types/combinations/exercise. Links were captured in the original 2026-12-08 survey
in git history (`git log -- docs/options/OPTIONS_SYSTEM_SURVEY.md`).
