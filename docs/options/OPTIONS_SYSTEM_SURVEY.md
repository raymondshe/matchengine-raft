# Options trading system — survey, feature inventory and design principles

**Status:** research and planning input, 2026-12-08. No behavior or wire/snapshot change is
proposed by this document.

> **Update 2026-12-09:** the component architecture and V1 design are in
> [`OPTIONS_SYSTEM_DESIGN.md`](./OPTIONS_SYSTEM_DESIGN.md). This survey remains the market and
> feature-inventory input; the design document owns the target topology and phased gates.
>
> **Engine grouping update 2026-12-09:** the design reuses the existing spot supervisor mode to
> pack one single-symbol engine per contract into 3-pod family shards. Multi-book is a deferred
> alternative; the comparison and trigger are in
> [`OPTIONS_ENGINE_GROUPING.md`](./OPTIONS_ENGINE_GROUPING.md).

**Scope:** a centralized, exchange-operated **options market** built on the existing
matching-engine, spot-ledger, perpetual-ledger, market-data, BFF, terminal and Kubernetes control
plane stack. This is not a retail brokerage, a portfolio tracker or an on-chain options AMM.

**Method:** public venue documentation and the repository's existing design/implementation docs.
Venue parameters change; re-check them before using any number as a product rule.

**Related repository documents:**

- [`SHARED_COMPONENTS.md`](../SHARED_COMPONENTS.md) — what is already shared and worth extracting.
- [`PERPETUAL_DESIGN.md`](../perp/PERPETUAL_DESIGN.md) — separate-ledger, outbox, mark, risk and
  liquidation decisions that transfer to options.
- [`PERPETUAL_INDUSTRY_NOTES.md`](../perp/PERPETUAL_INDUSTRY_NOTES.md) — competitive method and
  "what not to copy".
- [`ORDER_TYPES_V11.md`](../ORDER_TYPES_V11.md) — the current order type and matching surface.
- [`LIQUIDATION_AND_FUNDING.md`](../perp/LIQUIDATION_AND_FUNDING.md), [`MARK_PRICE.md`](../perp/MARK_PRICE.md),
  [`MATCH_RESULTS.md`](../MATCH_RESULTS.md), [`PERFORMANCE.md`](../PERFORMANCE.md).
- [`ledger/README.md`](../../ledger/README.md), [`perp_ledger/README.md`](../../perp_ledger/README.md),
  [`match_engine/README.md`](../../match_engine/README.md),
  [`order_system/README.md`](../../order_system/README.md),
  [`market_data_system/README.md`](../../market_data_system/README.md),
  [`k8s_control_plane/README.md`](../../k8s_control_plane/README.md),
  [`trading_terminal/README.md`](../../trading_terminal/README.md).

---

## 1. Executive summary

Options are a different derivative product from spot and perpetual futures, not just another
symbol on the current engine:

- payoff is nonlinear (delta, gamma, vega, theta, rho);
- every contract has an **expiry**, a strike, a right (call/put), an exercise style and a
  settlement style;
- the **mark price** is a model/surface output, not a last trade;
- **expiry, exercise, assignment and settlement** are first-class lifecycle operations;
- short options need a different margin model from linear perps;
- the tradeable universe is a **chain** of many expiries and strikes, not one instrument;
- multi-leg strategies, RFQ, block trades and auctions are normal market structure at scale.

The existing platform already has most of the infrastructure needed to build this:

- deterministic matching and order-book primitives;
- exact 18-decimal money and a replicated event log;
- an asset ledger with accounts, holds, outbox, dispatcher, ingestor, fees and settlement;
- a separate perp ledger with positions, margin, risk indexes, mark checkpoints, conditional
  orders, liquidation, insurance/ADL and chunked sweeps;
- a mark/risk worker pattern and NATS/Aeron market data;
- ledger-only order entry with an outbox dispatcher as the sole engine writer;
- the control plane, terminal, backup/restore, HA and bounded read paths (#43b).

**Recommended first product shape:** European, cash-settled, single-leg options on one liquid
ETF/fiat underlying, using **QQQ/USD** as the reference example, quoted and settled in the quote
asset (USD), with a contract-family supervisor that **reuses the existing supervisor mode** to pack
one existing engine per contract into 3-pod family shards, a separate options ledger, auto-exercise
of in-the-money contracts, stress-based short-option margin with a policy leverage cap, and
single-leg CLOB trading. Crypto underlyings and USDT use the same model with different asset fields.
A multi-book engine group is a deferred alternative
([grouping note](./OPTIONS_ENGINE_GROUPING.md)).
Do **not** start with American exercise, physical delivery, complex order books, portfolio margin
across spot/perp/options, or on-chain consensus.

The main new build items are:

1. an option contract/reference-data model;
2. a contract-family supervisor/control layer that reuses the existing supervisor mode to start,
   stop and pack one existing engine per contract into 3-pod family shards;
3. a separate options ledger with positions, collateral, exercise and expiry settlement;
4. an off-ledger pricing/volatility service that produces marks, IVs and Greeks;
5. an expiry/settlement worker and deterministic settlement record;
6. an options risk/margin engine and, later, a portfolio-margin aggregator;
7. a chain-aware market-data schema, BFF/terminal experience and control-plane CRDs;
8. a dynamic market-data discovery path so a new contract engine is served without a market-data
   restart;
9. a combo/RFQ/auction service only after the single-leg product is proven.

---

## 2. Market survey

The comparison below is deliberately a product/architecture survey, not a claim that every venue
uses the same rules. "Crypto" and "TradFi" differ most on exercise style, settlement and margin.

| Venue / class | Contract style | Exercise and settlement | Margin / risk | Execution model and notable features | Implication for this platform |
|---|---|---|---|---|---|
| **Deribit** (crypto) | European, cash-settled; BTC/ETH and linear USDC options | Auto-exercises in-the-money contracts at expiry; settlement from the venue's expiry price | Standard and **portfolio margin**; scenarios for spot move and implied-volatility range | CLOB, IV-priced limit orders, combos, RFQ/block, portfolio margin | Best reference for crypto V1: European, cash settlement, IV orders, portfolio risk later |
| **Binance Options** (crypto) | European, USDT cash-settled; contract unit and strike interval rules | Auto-exercise of ITM at expiry; exercise fee applies | Options account plus portfolio-margin modes for eligible users | CLOB, RFQ/block, STP modes, contract-spec and listing rules | Confirms USDT premium/settlement and RFQ as a later requirement |
| **OKX Options** (crypto) | European; contracts are coin-settled (BTC/ETH), stablecoins can be margin in portfolio/cross modes | Cash-settled ITM at expiry; automatic exercise | Cross, isolated and portfolio margin; multi-currency collateral in some modes | CLOB, RFQ, portfolio margin, Greeks/risk views | Settlement asset and collateral asset must be separate fields; do not hardcode USDT |
| **Bybit Options** (crypto) | European, USDC-settled; UTA/portfolio margin; "Perp Options" is an adjacent product | Auto-exercise at expiry; cash settlement | UTA/portfolio margin; cross/isolated; risk limits | CLOB, RFQ, options chain and strategy tools | USDC is a first-class premium/settlement asset; chain UI matters |
| **Cboe** (US listed) | Equity/index options; American-style equity options and European-style cash-settled index products | Exercise/assignment through OCC; physical for many equity products, cash for index products | Reg T and portfolio margin; strategy/spread margining | **Complex order book up to 16 legs**, complex auctions, AIM/COA price improvement, stop-complex auctions | The mature end-state: complex books and auctions are separate, heavily tested services |
| **CME** (options on futures) | American-style options on futures; exercise into the underlying future | Exercise/assignment, pro-rata pairing, clearing-member process | **SPAN** scenario margin and spread offsets; block trades | Central limit book plus blocks; futures-options clearing workflow | SPAN/portfolio stress is the long-term margin target; assignment is a real clearing operation |
| **IBKR** (broker) | US and international options; American and European depending on product | Customer exercise/assignment instructions; broker/clearing handling | Reg T and portfolio margin; combo/spread recognition | 100+ order types, combination orders across options/stock/futures, strategy builders | The BFF/terminal must represent multi-leg orders without pretending they are one engine order |

Our V1 reference example is **QQQ/USD**, an ETF/fiat pair. The crypto venues are the closest
API/liquidity precedent; Cboe/CME/IBKR are the equity-option reference. The European, cash-settled,
single-leg shape applies to the QQQ/USD example with a 100-share contract unit and USD quote asset.

**What the leaders converge on:**

1. **European cash settlement dominates crypto options.** It removes early exercise,
   assignment pairing and physical delivery from the first product. TradFi keeps American/physical
   because the underlying and clearing model require it.
2. **ITM auto-exercise is the default.** Holders do not need an explicit instruction for a
   cash-settled European contract; exercise is an expiry process, not a matching event.
3. **Mark and IV are separate from execution price.** Deribit supports IV-priced orders; every
   serious venue publishes mark/IV/Greeks and uses a surface or scenario model for risk.
4. **Short options are margined by stress, not by a simple percentage of premium.** Portfolio
   margin/SPAN are the mature forms; a simple initial/maintenance stress model is a valid v1.
5. **RFQ/block/combo is normal at scale.** A single-leg CLOB is not the whole product. Cboe's
   complex book and auctions show the operational depth; crypto venues use RFQ/combos as the
   lighter-weight equivalent.
6. **Expiry is an operation.** Trading cutoff, halt, open-order cancellation, settlement-price
   determination, exercise, assignment, fee and position cleanup are all lifecycle steps.
7. **The chain is a data product.** Option chain snapshots, per-contract BBO/trades, IV/Greeks,
   underlying index, open interest, settlement and expiry calendars are first-class APIs.
8. **Risk/clearing is separate from matching.** The order book does not own collateral, positions,
   exercise or margin, even when the same organization operates both.
9. **Hundreds of series, few really liquid.** Most strikes/expiries are thin. Listing gates,
   market-maker programs and data conflation matter more than raw matching throughput.
10. **Cross-product margin is the competitive end-state.** Spot, perp and options collateral
    offsets are standard at top venues; it is not a v1 requirement but it must be designed for.

**What not to copy for this platform:**

- a fully on-chain order book/AMM; this system already has a permissioned Raft deployment;
- one insurance/clearing fund per option series at scale;
- last-trade marks or liquidation triggers;
- a "full chain" JSON read on every poll;
- American/physical exercise in the first release;
- portfolio margin on the fill hot path.

---

## 3. Feature inventory

Priorities are relative to the recommended crypto V1. "V1" does not mean every item is required on
day one; it means the product is incomplete without it.

### 3.1 Contract and reference data

| Feature | V1 | Notes |
|---|---|---|
| Underlying identity | yes | Index/underlying id, spot or futures reference, quote/settlement asset |
| Expiry timestamp and timezone | yes | UTC expiry and settlement cutoff; no wall-clock reads in apply |
| Strike and tick | yes | Exact decimal strike; strike increments by listing policy |
| Right | yes | Call or put |
| Exercise style | yes | V1 European; American is a later contract field, not a hidden assumption |
| Settlement style | yes | V1 cash; physical is a later field |
| Contract multiplier | yes | Premium and payoff = price × multiplier × contracts |
| Premium/settlement asset | yes | May differ from margin/collateral asset (OKX is the warning) |
| Tick/lot/min order/max order | yes | Exact 18-scale `Fixed`; chain-specific listing rules |
| Listing/expiry/settlement states | yes | Draft → Listed → Trading → CloseOnly → ExpiryHalt → Settling → Settled/Delisted |
| Auto-exercise threshold | yes | ITM by more than fee/minimum; deterministic rule |
| Settlement-price source | yes | Index/TWAP/venue rule; recorded with evidence |
| Price bands and max position | yes | Per contract and per account; risk controls |
| Fee schedule | yes | Premium fee, exercise fee, settlement fee; maker/taker policy |
| Adjusted contracts / corporate actions | later | New contract id when the deliverable changes; never mutate a live contract |
| Series/expiry calendar | yes | Listing cycle, last trading day, settlement day |

### 3.2 Trading and order entry

| Feature | V1 | Notes |
|---|---|---|
| Single-leg central limit order book | yes | One book per contract; price-time priority |
| Limit and market orders | yes | Market orders need protection/price bands |
| IOC/FOK/GTD/Day/post-only | yes | Reuse the engine's existing order types |
| Stop and stop-limit | later | Useful, but not essential for the first chain |
| Iceberg/pegged/trailing/market-to-limit | later | Reuse only where the product/venue permits |
| STP | yes | Reuse the engine's STP policy; options add contract-level identity |
| Mass cancel / cancel-on-disconnect | yes | Market-maker safety |
| Price bands and fat-finger checks | yes | Premium bands and underlying move bands |
| Max order / max position / exercise limit | yes | Risk parameters, not UI-only limits |
| Close-only / expiry halt | yes | Before expiry and on risk events |
| IV-priced orders | later | Deribit-style; BFF can translate IV to premium |
| Combo / multi-leg orders | later | Separate combo/RFQ service; do not fake one engine order |
| RFQ / block trades | later | Atomic clearing batch; not part of the first CLOB |
| Auctions / price improvement | later | Cboe-style complex auctions; separate service |
| Market-maker program | later | Quotes, obligations, rebates, protections and surveillance |
| Implied matching / complex book | later | Significant matching and clearing complexity |

### 3.3 Pricing, mark and market data

| Feature | V1 | Notes |
|---|---|---|
| Underlying index / reference price | yes | Quorum/median, staleness and deviation guards |
| Forward/rate/dividend inputs | yes | Crypto can use a simple forward; equity needs dividends/borrow |
| European pricing model | yes | Black-Scholes/Merton or Black-76 for forwards/futures |
| American pricing model | later | Binomial/BAW/other; depends on exercise style |
| IV solver and volatility surface | yes | Per expiry/strike, bid/ask IV, mid IV, arbitrage/fit checks |
| Mark price | yes | Surface/model value with stale/outlier fallback, never last trade |
| Greeks | yes | Delta/gamma/vega/theta/rho; higher-order Greeks for risk later |
| Settlement price | yes | Deterministic expiry reference, recorded |
| Chain snapshot | yes | Paginated by expiry/strike; bounded, conflated |
| Per-contract BBO/trades | yes | Reuse market-data feed; add option metadata and dynamic contract discovery (no restart) |
| Open interest / volume | yes | Per contract and expiry |
| Historical bars/trades | yes | Reuse TDengine; per-contract series and retention policy |
| IV/Greeks stream | yes | Read model; not a replicated ledger tick |
| Public status/expiry calendar | yes | Trading halt, cutoff, settlement, delisting |

### 3.4 Positions, premium and settlement

| Feature | V1 | Notes |
|---|---|---|
| Long/short option positions | yes | Per account and contract; average premium/cost basis |
| Premium cashflow | yes | Buyer pays, seller receives; exact fees |
| Collateral hold for short options | yes | Separate from long premium |
| Realized/unrealized PnL | yes | Mark-based for risk; no funding accrual |
| Exercise | yes | European auto-exercise; explicit instruction optional |
| Assignment | later | Physical/American; allocation algorithm and notices |
| Cash expiry settlement | yes | Payoff in settlement asset; zero-sum clearing |
| Physical delivery | later | Requires deliverable and underlying settlement integration |
| Expiry open-order cleanup | yes | Cancel, settle, delist; idempotent |
| Fee accounting | yes | Premium/exercise/settlement fees to clearing/fee accounts |
| Corporate actions / adjusted contracts | later | New contract ids and deliverable changes |
| Position limits / exercise limits | yes | Enforced pre-trade and at expiry |
| Clearing account / zero-sum invariant | yes | Reuse ledger internal-account and reconciliation patterns |

### 3.5 Margin and risk

| Feature | V1 | Notes |
|---|---|---|
| Long option paid in full | yes | Premium is the maximum loss |
| Short option initial/maintenance margin | yes | Stress model + percentage floor; see [`OPTIONS_MARGIN_AND_LEVERAGE.md`](./OPTIONS_MARGIN_AND_LEVERAGE.md) |
| Writer leverage / margin mode | yes | Cash-secured puts or margin; policy cap 5× standard / 8× market maker; **premium is not the margin base** |
| Short-call risk | yes (margin) | Quote-asset-only cash-secured/covered calls are not offered; margin + limits + liquidation |
| Spread/covered recognition | later | Requires portfolio/strategy awareness |
| Scenario stress | yes (simple) | Spot move, vol move, time decay; deterministic |
| Greeks aggregation | yes | Account/underlying/expiry views; limits |
| Portfolio margin / SPAN | later | The long-term target; reuse perp risk patterns only after options risk is proven |
| Cross-product margin (spot/perp/options) | later | Aggregator reads all ledgers; not on the fill path |
| Margin calls / close-only | yes | Deterministic state and notifications |
| Liquidation of short options | yes | Reduce-only IOC/auction, backstop at bankruptcy price; not a linear perp close |
| Clearing fund / insurance | V1 pool | Fund from fees/liquidation penalties; socialized loss/ADL later |
| Concentration / large-trader / exercise limits | later | Regulatory and market-integrity controls |
| Risk decision log | yes | Record mark/IV/Greeks/epoch/position version used |

### 3.6 Lifecycle and operations

| Feature | V1 | Notes |
|---|---|---|
| Listing calendar and series creation | yes | Control-plane driven; immutable after listing |
| Expiry scheduler | yes | Cutoff, halt, cancel, settle, delist |
| Settlement record and evidence | yes | Replicated decision; no wall clock in apply |
| Expiry retry/idempotency | yes | Restart-safe; no double settlement |
| Trading halt / kill switch | yes | Per underlying, expiry, contract or account |
| Corporate actions | later | Adjusted contracts and new series |
| Market surveillance | later | Trade review, manipulation, exercise anomalies |
| Regulatory reporting | later | Jurisdiction-dependent |
| Fee/rebate administration | yes | Versioned fee schedule |
| Audit/console | yes | Reuse operational console/manager |
| Backup/restore/HA | yes | Reuse engine and ledger drills |

### 3.7 APIs and UI

| Feature | V1 | Notes |
|---|---|---|
| Contract/chain metadata API | yes | Expiries, strikes, rights, status, fees |
| Binance Options-compatible API | yes | Public `/eapi/v1` + `/market`/`/public` streams; private `/eapi/v1` + `/private/stream`; LIMIT core, MARKET/margin extensions; see [`OPTIONS_BINANCE_API.md`](./OPTIONS_BINANCE_API.md) |
| Native chain snapshot API | yes | `/options/v1/chain`; bounded/paginated IV/Greeks/BBO |
| Single-leg order/cancel/amend | yes | Ledger-only BFF path; `/eapi/v1/order` compatible |
| Positions/orders/exercise history | yes | Per-user, paginated |
| Expiry calendar/status | yes | Cutoff/settlement |
| Options trading UI | yes | Binance-referenced chain-first layout, expiry/strike filters, margin ticket, payoff, positions/orders/history; see [`OPTIONS_TRADING_UI.md`](./OPTIONS_TRADING_UI.md) |
| Terminal chain and ticket | yes | Chain, Greeks, payoff, strategy builder and IV surface |
| Strategy builder | yes (preview) | Multi-leg presets/custom legs, payoff/breakevens and IV smile/wireframe; atomic combo execution/RFQ remain later |
| RFQ/block UI | later | Separate workflow |
| Portfolio risk view | later | Cross-product aggregation |
| Binance native extensions | yes | Margin quote, effective leverage, health, chain and expiry reads under `/options/v1` |

### 3.8 Explicitly later / not V1

- American exercise and assignment.
- Physical delivery and deliverable management.
- Combo/complex order book, auctions and implied matching.
- RFQ/block trading and market-maker obligations.
- Portfolio margin across options, spot and perp.
- Multi-underlying portfolio margin, subaccounts and cross-collateral.
- Corporate actions/adjusted contracts and equity/futures options.
- Regulatory reporting and exchange licensing details.
- A fully on-chain/AMM options venue.

---

## 4. Design principles

1. **The matching engine matches; it does not own money, positions, marks or exercise.**
   Keeping the engine collateral-free preserves deterministic matching, replay and the existing
   `MatchEngineRequest` boundary. Options add contract metadata and books, not balances.

2. **The options ledger is the authority for premium, collateral, positions, exercise and
   settlement.** A fill and its premium/position/fee changes must be one atomic ledger entry in
   the options ledger, exactly as the perp ledger owns perp collateral and positions.

3. **Use a separate options ledger with its own wire/snapshot release train.** Options introduce
   nonlinear risk, expiry and exercise state. Extending the spot or perp ledger would couple
   unrelated release and rollback schedules and mix product schemas.

4. **One contract, one existing engine; a family is a management grouping.** Contract identity is
   immutable and explicit. V1 runs one unchanged engine/Raft group per contract and reuses the
   existing supervisor mode to pack a family into 3-pod shards. Do not change the matching state
   machine for V1; packing multiple contracts into one multi-book engine is a later measured
   option.

5. **The contract lifecycle is a deterministic replicated state machine.** Listing, cutoff, halt,
   settlement-price record, auto-exercise, cash settlement and delisting are commands/decisions
   in the ledger. `apply` never reads a wall clock or a live mark; the worker records the evidence
   and the sequence it used.

6. **Execution price and mark are different things.** The book determines execution price. The
   mark is a surface/model output with stale/outlier/underlying guards. PnL, margin and exercise
   use the recorded mark/settlement, never the last trade.

7. **Analytics may use floating point off-ledger; money never does.** Premiums, strikes, fees,
   collateral, settlement amounts and ledger decisions use exact `Fixed`/canonical decimal.
   Model IVs/Greeks are read-model/worker values; if a decision carries them, store exact scaled
   decimals/evidence, not `f64` in replicated state.

8. **Expiry is a batch/clearing operation, not a matching trick.** Stop trading, cancel open
   orders, freeze the contract, determine settlement, exercise/settle, pay fees, release collateral
   and delist as explicit idempotent steps. Restart at any point must not double-settle.

9. **Risk is portfolio-aware in the end-state, but staged in V1.** Long premium is paid in full;
   short options get a conservative stress margin and limits first. Portfolio/SPAN and
   cross-product offsetting come later through a separate aggregator, not by changing the fill
   path.

10. **Complex orders are a separate service.** Single-leg CLOB first. Combos, RFQ, blocks and
    auctions must not be encoded as fake single-leg engine orders; if legs cannot be atomic in one
    options cell, the product must reject or explicitly model leg risk.

11. **Read paths are bounded and paginated.** Reuse #43b: never clone a full chain/order book into a
    console response. Paginate by expiry/strike/contract, cap responses and cache read models.

12. **Ledger-only entry, outbox dispatcher, ordered ingestor.** Reuse the existing ownership
    contract: the BFF creates a durable intent, the dispatcher is the sole engine writer, the
    ingestor applies ordered events back to the options ledger. No second writer.

13. **Exact event order and replay.** Option fills, exercises and settlements use the same
    `(log_index, ordinal)` event discipline and idempotent keys. Settlement and exercise records
    must be replayable without recomputing a live mark.

14. **Separate reference data from risk state.** Contract terms are immutable reference data;
    volatility, marks and Greeks are observations; positions and decisions are replicated state.
    Do not put the volatility surface into the ledger tick stream.

15. **Safety gates are first-class.** Price bands, mark staleness, underlying deviation,
    trading halts, expiry cutoffs, max order/position/exercise limits, STP, mass cancel and a
    kill switch are required before market-maker flow.

16. **HA, backup, observability and security are product requirements.** Reuse the existing
    Raft/backup/restore/HA patterns from day one; an options market without recoverable positions
    and settlement records is not acceptable.

17. **Product complexity is earned by tests.** American exercise, physical delivery, portfolio
    margin and combos are not "more fields"; each needs conformance, expiry, failure and replay
    tests before it is exposed.

---

## 5. Architecture options and recommendation

### 5.1 Where the options ledger lives

| Option | Pros | Cons | Verdict |
|---|---|---|---|
| Extend the spot ledger | Reuses accounts/holds/fees immediately | Couples spot release train; no derivative positions/risk; spot wire becomes options-aware | Reject |
| Extend the perp ledger | Reuses positions, margin indexes, decisions, liquidation and insurance | Nonlinear options change the perp schema and risk semantics; couples perp and options releases | Accept only for a small prototype |
| **Separate options ledger** | Independent wire/snapshot; options-specific positions/exercise/margin; blast radius; reuse patterns | New service, new backups/alerts, collateral bridge/portfolio aggregator | **Recommended** |

The options ledger should own option accounts, premium holds, short-option collateral, positions
by contract, exercise/settlement state, fee/clearing accounts and risk decisions. Collateral enters
from spot (and later perp) through the existing idempotent bridge pattern. A separate ledger does
not mean a separate collateral pool forever: a portfolio-margin aggregator can read all ledgers
later.

### 5.2 How contracts map to matching-engine Raft groups

| Option | Pros | Cons | Verdict |
|---|---|---|---|
| **One engine per contract + supervisor packing** | Zero matching-state change; contract isolation; independent restart/upgrade/expiry retirement; reuses the existing spot supervisor and `processes.json` add/remove | Many processes per chain; 20-contract shard cap; ID/port/data-dir allocation; control-plane churn | **Recommended now (2026-12-09)** |
| One family engine (many books per Raft group) | Fewer processes/groups; 3 pods for hundreds of contracts | Requires contract-aware engine state, per-book sequences, snapshot/wire changes; larger failure domain | Deferred until the live chain outgrows packing |
| One family per underlying | Fewest groups; cross-expiry state in one place | Large state; one hot expiry can dominate; expiry reset in one group | Later scale option |

The V1 family is a **management grouping**, not one state machine. Each contract keeps the existing
one-symbol engine semantics; the options ledger maps `contract_id` to the engine target/`symbol_id`.
The supervisor allocates IDs/ports/data directories, initializes the Raft group, applies
`ConfigureSymbol`, registers the contract with the market-data service, waits for readiness and
drains/stops it. It reuses the spot supervisor mode, so an add/remove starts or stops one child per
pod without a pod-template change. A contract-aware multi-book engine is a later option only if the
live contract count or shard/stream count outgrows packing
([grouping note](./OPTIONS_ENGINE_GROUPING.md)).

### 5.3 Pricing and mark service

Keep pricing off the ledger:

- `options-pricer` consumes underlying/index/forward/rate inputs and current quotes;
- computes IVs, a per-expiry/right surface, fair/mark premiums, Greeks and settlement references;
- publishes a latest-value view over NATS and HTTP for the BFF, market data and risk workers;
- records only **decisions/checkpoints** in the ledger (`SetOptionMarkCheckpoint`, exercise
  decisions, risk decisions with mark/IV/epoch);
- never writes every tick to the options WAL.

### 5.4 Expiry / exercise / settlement service

A dedicated worker (or a leader-elected control job) drives:

1. cutoff/close-only announcement;
2. halt and cancel open orders;
3. settlement-price observation and deterministic record;
4. ITM determination and auto-exercise;
5. cash settlement (or later assignment/physical delivery);
6. fee/settlement postings, collateral release, position close;
7. contract delisting and read-model status.

Each step is an idempotent replicated command. The worker may retry; the ledger is the authority.

### 5.5 Multi-leg, RFQ and blocks

Keep these out of the single-leg matcher:

- Single-leg V1: CLOB only.
- Later: a combo/RFQ service represents a strategy, validates leg risk, requests quotes, and
  submits one atomic options-ledger batch when all legs are in the same clearing cell.
- If legs span different options cells/underlyings, either reject or expose explicit leg risk; do
  not claim atomicity.
- Auctions/price improvement are a separate, tested workflow, not a flag on the engine.

### 5.6 Recommended V1 topology

```text
terminal / API client
        │  order ticket + chain
        ▼
shared order BFF ──► options ledger (PlaceOptionIntent / Cancel / Amend + outbox)
        │                         │
        │                         ├── options-dispatcher (sole engine writer) ──► family supervisor shard
        │                         │        (one unchanged engine / Raft group per contract)
        │                         └── options-ingestor ◄── ordered fills / lifecycle
        │
        ├── contract-family supervisor ──► family supervisor shard (start / init / stop)
        │                              └──► market-data registration (ready ack)
        │
        └── options-pricer / vol surface ──► NATS mark/IV/Greeks ──► market data ──► terminal
                                                                    (dynamic symbol add)
                                      │
                                      └── risk workers / expiry worker ──► options ledger decisions

control plane ──► OptionSeries / OptionExpiry / OptionsRiskPolicy CRDs
backup/restore, HA, observability and bounded reads are reused.
```

---

## 6. Reuse map

### 6.1 Reuse directly (or with small extensions)

| Existing component | Reuse | Options enhancement |
|---|---|---|
| `Fixed`, `AssetId`, `VolumeUnit`, fee/asset enums | Exact money, premium, strike, multiplier, fees | Add option premium/contract units and scaling rules; no `f64` in state |
| `match_engine/src/order_book` | Price-time matching, limit/market, IOC/FOK/GTD/Day, post-only, stop, iceberg, pegged, STP, amend/cancel | Reuse unchanged; map each contract to its own engine target/symbol; no matching-state change |
| Engine WAL/snapshot/replay | Deterministic durable state and snapshots | Reuse unchanged per contract; no options fields in the engine |
| Engine gRPC/client/read policy | Writes, reads, linearizable/follower reads | Reuse unchanged; the options ledger/BFF owns the contract→target mapping |
| `ledger` accounts/holds/outbox/dispatch/ingest/fees | Premium and collateral accounting patterns; idempotent transfer/settlement | New options commands/events and clearing accounts; do not mutate spot schema |
| `perp_ledger` outbox/leases/batches/ingest/router | Order saga, sole writer, leased claims, ordered fills, cross-cell discipline | New option event/page types and contract positions |
| `perp_ledger` mark/decision/checkpoint pattern | Store decisions, not tick streams | Option mark/IV/Greeks checkpoint and exercise/settlement decisions |
| `perp_ledger` insurance/ADL/liquidation patterns | Shortfall and risk-decision machinery | Options-specific stress/close-out; do not copy linear liquidation math |
| `perp_ledger` funding sweep chunking | Bounded chunked processing pattern | Reuse for expiry settlement/exercise batches (not funding) |
| `perp_ledger` conditional/TP-SL worker | Mark-triggered decisions | Add option premium/underlying/IV triggers later |
| `perp-bridge` | Idempotent collateral transfer and reconciliation | Move quote-asset collateral (USD/USDT) to the options ledger; keep escrow semantics |
| `market_data_system` NATS/Aeron/TDengine/WS | Transport, fan-out, conflation, history | Add option metadata, chain, IV/Greeks, expiry and settlement fields, plus runtime symbol discovery for new contract engines |
| `order_system` BFF | Multi-target, ledger-only entry, 202 handoff, freeze/position views | Add chain/ticket, option risk preview, exercise/positions |
| `trading_terminal` | Chart, book, ticket, wallet, positions | Add option chain, strategy/payoff, Greeks, exercise history |
| `k8s_control_plane` | CRDs, operator, renderer, rollouts, backups | Add `OptionUnderlying`/`OptionSeries`/`OptionExpiry`/`OptionsRiskPolicy` |
| `#43b` bounded reads | Pagination/cap discipline for large books | Chain/expiry pages instead of full-chain responses |
| Backup/HA/observability | Raft/ledger drills, probes, dashboards | Option-specific metrics and settlement alerts |

### 6.2 Reuse with significant adaptation

| Existing component | Why not direct | Adaptation |
|---|---|---|
| One-symbol engine process | A chain has many contracts | Keep one unchanged single-symbol engine process per contract. Reuse the existing supervisor mode to pack those processes into 3-pod family shards (one process per contract per pod; #54); multi-book is a deferred alternative if the live chain outgrows packing. |
| Perp position/PnL engine | Options payoff and Greeks are nonlinear; perp funding is irrelevant | New options position/cost basis/PnL and risk model; reuse storage/outbox/decision patterns |
| Perp mark/liquidation | A linear mark is insufficient for short options | Vol surface + scenario/Greeks risk; option-specific liquidation/RFQ |
| Perp/mark market-data schema | No expiry/strike/right/IV/Greeks | Add a versioned option stream/chain schema |
| BFF state cache | A full-book/all-user clone is unacceptable at chain scale | Per-user/per-expiry pages; option-chain read models; #43b |
| Control-plane `TradingSymbol`/`SymbolShard` | One symbol per engine; options are families and expiries | Extend the CRD model with contract families and expiry lifecycle |

### 6.3 New components

| Component | Responsibility | Why it cannot be an existing component |
|---|---|---|
| Options contract registry / listing | Immutable contract terms, listing/expiry calendar, status | New product reference data and lifecycle |
| Options pricing/volatility service | Underlying/forward, IV solver, surface, mark, Greeks | Off-ledger analytical model; not in the matching state machine |
| Options ledger | Premium/collateral, positions, exercise/settlement, risk decisions | Separate wire/snapshot and nonlinear risk release |
| Expiry/exercise/settlement worker | Cutoff, halt, settlement record, auto-exercise, cash settlement | New deterministic lifecycle; not matching |
| Options margin/risk engine | Stress IM/MM, writing leverage, Greeks, limits, liquidation decisions | Nonlinear risk; perp engine only covers linear positions |
| Combo/RFQ/auction service | Multi-leg strategy, RFQ, blocks, auctions | Separate workflow and atomicity contract; never fake single-leg orders |
| Market-data discovery registry | Register/heartbeat/retire contracts; add feed, WS and history at runtime | The current service is built from a static `--symbol` list; options adds contracts continuously |
| Options chain read model | Chain snapshots, IV/Greeks, filters, pagination | Chain-scale read path; bounded, conflated, cached |
| Option chain terminal UI | Strikes/expiries, Greeks, payoff, positions/exercise | New product UX on the existing terminal |

### 6.4 What not to reuse

- **Perp funding.** Options have no funding; do not add a funding index to option contracts.
- **Linear perp PnL/liquidation math.** A mark move does not map linearly to option risk.
- **A multi-book engine for V1.** Keep one unchanged single-symbol engine process per contract;
  reuse the existing supervisor mode to pack those processes into 3-pod family shards (#54), and
  keep the matching state machine one symbol per group. A multi-book engine is deferred until the
  live contract count or shard/stream count outgrows packing
  ([grouping note](./OPTIONS_ENGINE_GROUPING.md)).
- **Full-book/full-chain reads.** Reuse #43b and paginate.
- **`f64` in replicated state.** Use exact money; keep analytics off-ledger.
- **A spot/perp ledger schema extension for options.** Use a separate options ledger, then
  portfolio aggregation later.
- **On-chain consensus/AMM mechanics.** This platform is a permissioned Raft exchange.

---

## 7. Data model sketch

### 7.1 Contract terms (immutable after listing)

```text
OptionContractId
  underlying_id / underlying_index_id
  quote_asset / settlement_asset / premium_asset
  expiry_ts / last_trade_ts / settlement_ts
  strike (Fixed) / right (Call|Put)
  exercise_style (European|American)
  settlement_style (Cash|Physical)
  contract_multiplier
  price_tick / quantity_lot / min_order / max_order
  auto_exercise_rule
  price_band / max_position / max_exercise
  fee_schedule_id / margin_policy_id
  status (Draft|Listed|Trading|CloseOnly|ExpiryHalt|Settling|Settled|Delisted)
  created_seq / updated_seq
```

### 7.2 Replicated state (options ledger)

```text
OptionAccount(user, asset) -> available/held
OptionPosition(user, contract) -> long/short, contracts, cost basis, premium paid/received,
                                   mark, unrealized/realized PnL, margin hold
OptionHold(user, asset, contract/order) -> remaining
OptionIntent / OptionOrder / OptionOutbox -> submit/cancel/amend, engine_sequence,
                                             contract_id, status
OptionExercise(contract, user, contracts, decision_id, settlement_price, state)
OptionSettlement(contract, epoch, price, evidence, exercise/settlement batch)
OptionRiskDecision(decision_id, account/position seq, mark/IV/Greeks/epoch, action)
OptionMarkCheckpoint(epoch, per-contract marks/IVs) -- optional coarse record
```

### 7.3 Read models / off-ledger

```text
OptionChainSnapshot(underlying, expiry) -> strikes/rights, BBO, last, IV, Greeks, OI, volume
OptionVolSurface(underlying, expiry) -> strike/right IVs, fit diagnostics
OptionMarkView(contract) -> mark, IV, Greeks, underlying, timestamp, staleness
OptionExpiryCalendar -> cutoff, halt, settlement, delisting
```

### 7.4 Lifecycle states

```text
Draft -> Listed -> Trading -> CloseOnly -> ExpiryHalt -> Settling -> Settled -> Delisted
                             \-> Halted (risk/ops) -> Trading/CloseOnly/Settled
```

Every transition is a replicated, idempotent command or worker decision with an audit reason.

---

## 8. Expiry, exercise and settlement

### 8.1 European cash settlement (V1)

1. **Cutoff:** stop accepting risk-increasing orders; allow close-only cancels/closes until the
   venue cutoff.
2. **Halt:** cancel remaining open orders; freeze the contract.
3. **Settlement price:** obtain the underlying/index reference under the published rule
   (time window, quorum, fallbacks); record the exact number and evidence in the ledger.
4. **ITM determination:** `call: max(0, settlement - strike)`, `put: max(0, strike - settlement)`,
   multiplied by contract multiplier and contracts.
5. **Auto-exercise:** every ITM long position is exercised unless the contract rule has a
   minimum/fee threshold; OTM expires worthless.
6. **Cash postings:** debit/credit the clearing/option accounts in the settlement asset; pay
   exercise/settlement fees; release short-option collateral; close positions.
7. **State:** mark settled, remove from active chain, keep an immutable settlement record.

A centralized clearing account makes cash settlement zero-sum without bilateral assignment
pairing. The ledger must assert the asset/zero-sum invariants and make the whole expiry batch
idempotent.

### 8.2 American / physical (later)

- Early exercise requests need a cut-off, exercise window, assignment algorithm and notices.
- Assignment allocation (pro-rata/random/other) must be specified and tested.
- Physical delivery creates an underlying position/cash leg, deliverable metadata and corporate
  action handling.
- Never infer exercise/assignment from a UI action alone; the ledger owns the decision and the
  clearing batch.

### 8.3 Failure handling

- Settlement-price source unavailable → retry/fallback/halt, never invent a price.
- Partial settlement/restart → idempotent commands and a durable cursor; no double pay.
- Expiry worker crash → leader re-election resumes from the last committed step.
- A reconciled position/hold mismatch → block settlement and alert; do not force-close silently.
- Corporate action/contract adjustment → new contract id + old contract settlement; no mutation.

---

## 9. Margin and risk

### 9.1 V1 short-option margin and writing leverage

Start conservative and deterministic; the full model, formulas and worked examples are in
[`OPTIONS_MARGIN_AND_LEVERAGE.md`](./OPTIONS_MARGIN_AND_LEVERAGE.md).

- long options: premium paid in full; no margin beyond the premium;
- short puts: cash-secured (`K × multiplier × contracts`) or margin;
- short calls: margin only; a quote-asset-only naked call is not cash-secured, and covered calls need
  the underlying asset (later);
- margin base: `N = max(S,K) × multiplier × contracts`, **not** premium;
- short options: a scenario/stress requirement using spot ±30%, volatility +25 points and an
  expiry-day/pin case, plus a percentage floor and fees;
- initial margin `IM = max(1.10 × worst loss, 10% × N, N / leverage_cap)`; maintenance
  `MM = max(0.80 × worst loss, 8% × N)`;
- leverage cap: 5× standard, 8× approved market maker (proposed); effective leverage is usually
  lower because the stress requirement binds;
- one quote-asset margin account per underlying (USD for QQQ/USD), summing per-position requirements;
  no spread offsets and no long-option collateral in V1;
- account limits: max contracts, max short notional, max short gamma/vega, open interest and
  exercise limits;
- close-only at health 1.25 and liquidation at 1.00; a reduce-only IOC/auction/backstop/insurance
  waterfall, not a linear perp close.

### 9.2 Later portfolio margin

- Scenario matrix (spot ±, vol ±, time) across strikes/expiries/underlyings.
- SPAN-like spread recognition; cross-product collateral with spot and perp.
- A portfolio-margin **aggregator** reads positions from spot/perp/options ledgers and produces a
  combined requirement; it does not become a second writer of positions.
- Risk decisions record the exact mark/IV/Greeks/epoch and position version used.

### 9.3 Options-specific risk controls

- Underlying/index staleness and deviation; IV surface fit failure; missing quotes.
- Per-contract and per-expiry price bands; premium tick/lot.
- Max open interest/volume/position; large-trader/exercise limits.
- Expiry congestion: mass cancel, rate limits, close-only, settlement batch windows.
- Short-option concentration and pin risk near expiry.
- Market-maker obligations/protections; mass cancel/kill switch.

---

## 10. Open decisions for the planning round

| ID | Decision | Options | Recommendation |
|---|---|---|---|
| O1 | Ledger authority | Extend spot / extend perp / separate options ledger | Separate `options_ledger`; bridge collateral; later portfolio aggregator |
| O2 | V1 exercise/settlement | European cash / American cash / physical | European cash-settled |
| O3 | Engine grouping | Contract / underlying+expiry family / underlying | Reuse the existing supervisor mode: one existing engine per contract packed into 3-pod family shards; multi-book deferred until the live chain outgrows packing |
| O4 | V1 underlying universe | One ETF/fiat / crypto / several / equities | One liquid ETF/fiat underlying first (**QQQ/USD reference example**); crypto uses the same model |
| O5 | Premium/collateral assets | Quote asset (USD/USDT) / multi | Quote asset explicit: **USD for QQQ/USD**, USDT for crypto; no hardcoded stablecoin |
| O6 | Pricing model | Black-Scholes/Black-76 / stochastic/local vol / vendor | European Black-Scholes/Black-76 with a configurable surface |
| O7 | Settlement price | Single index / quorum median / TWAP | Quorum median + published window/fallback |
| O8 | Margin | Simple stress / SPAN-like / portfolio | Stress IM/MM + leverage caps (5×/8× proposed) + cash-secured puts; portfolio later |
| O9 | Complex orders | CLOB only / RFQ / combos+auctions | CLOB first; RFQ/combos as a separate phase |
| O10 | Options ledger sharding | One per underlying / user-range later | One per underlying; user-range cells later |
| O11 | Market-maker program | None / quoting obligations / rebates | Design limits/protections first; obligations later |
| O12 | Cross-product margin | Separate / aggregator / unified ledger | Aggregator reading existing ledgers; no hot-path unification |

Also decide: regulatory jurisdiction and product eligibility, listing/delisting authority,
settlement-price disputes, fee/rebate schedule, data retention, exercise notices, and whether
equity/index/futures options are in scope later.

---

## 11. Suggested phased plan and acceptance gates

### Phase 0 — contract model and reference data

- `OptionContract`, status machine, listing calendar, fee/margin policy fields.
- Deterministic contract ids; snapshot/wire version plan.
- Acceptance: create/load/settle a contract; invalid terms rejected; replay identical.

### Phase 1 — contract-family supervisor

- Reuse the existing supervisor mode: one existing engine per contract inside a 3-pod family
  shard, one child per contract per pod; the supervisor allocates IDs/ports/data dirs, initializes
  Raft, applies the symbol envelope, registers with market data, waits for readiness and
  drains/stops the child.
- Reuse order types; option validation/price bands stay in the BFF/options ledger.
- Acceptance: start/stop/restart a family with unique IDs/ports; init + `ConfigureSymbol`;
  registration + ready ack; graceful SIGTERM; matching smoke tests pass with no engine code change.

### Phase 2 — options ledger and premium/positions

- Place/cancel/amend intents, premium holds, positions, fees, outbox/dispatcher/ingestor.
- Reuse ledger patterns; exact zero-sum invariants.
- Acceptance: buy/sell premium, short collateral, fills/partial fills, restart/retry idempotency.

### Phase 3 — pricing, mark, chain and market data

- `options-pricer`, surface, marks/Greeks, chain snapshots, NATS/WS/TDengine schema.
- Dynamic contract discovery: the family supervisor registers a contract; market data adds the
  feed, WS catalogue and history writer without a restart; the target is enabled after `ready`.
- Bounded chain reads; stale/outlier guards.
- Acceptance: IV round-trip, mark/Greek consistency, chain paging/allocation cap, stale halt,
  add/retire a contract without a market-data rollout.

### Phase 4 — expiry and cash settlement

- Cutoff/halt/cancel, settlement record, auto-exercise, cash postings, delisting.
- Acceptance: ITM/OTM, exact payoff, zero-sum, restart at every step, no double settlement.

### Phase 5 — margin, leverage, limits and risk

- Short-option stress IM/MM, 5×/8× leverage caps, cash-secured/margin modes, account health,
  Greeks/limits, margin calls, close-only/liquidation/backstop/insurance.
- Acceptance: stress tables, leverage caps, quote/apply parity, health thresholds, liquidation
  waterfall, expiry pin/shortfall, risk decision replay and zero-sum.

### Phase 6 — BFF, terminal, control plane

- Chain UI, option ticket, positions/exercise, `OptionSeries`/`OptionExpiry` CRDs, rollouts,
  backups, alerts.
- Acceptance: end-to-end demo, operator listing/expiry, backup/restore drill.

### Phase 7 — portfolio and complex flow

- Portfolio-margin aggregator, RFQ/block, combos/auctions, American/physical if required.
- Acceptance: atomic multi-leg settlement, cross-product offset, assignment/physical drill,
  auction price improvement and surveillance.

---

## 12. Risks and questions to settle before implementation

1. **Liquidity:** most strikes are thin; how many listings can market makers support? What are the
   quoting obligations, tick sizes and rebates?
2. **Underlying quality:** one index, quorum, manipulation resistance, fallback and settlement
   window.
3. **Short-option tail risk:** stress model, close-out liquidity, clearing capital and insurance.
4. **Expiry congestion:** thousands of positions/orders at one timestamp; mass cancel, batch
   settlement, rate limits and worker sharding.
5. **Chain scale:** number of underlyings × expiries × strikes; data retention, chain paging and
   read conflation.
6. **Corporate actions/adjusted contracts:** equity/futures options need a deliverable and
   adjustment authority.
7. **Regulatory:** jurisdiction, licensing, exercise notices, position/exercise limits, reporting.
8. **Complex-order atomicity:** if legs span engines/ledgers, what is the product guarantee?
9. **Collateral reuse:** when can spot/perp/options collateral offset, and who is the authority?
10. **Settlement disputes:** price source failure, corrected settlement, and compensating entries.

---

## 13. Sources

### Repository

- [`SHARED_COMPONENTS.md`](../SHARED_COMPONENTS.md)
- [`PERPETUAL_DESIGN.md`](../perp/PERPETUAL_DESIGN.md)
- [`PERPETUAL_INDUSTRY_NOTES.md`](../perp/PERPETUAL_INDUSTRY_NOTES.md)
- [`PERPETUAL_SCALE_AUDIT.md`](../perp/PERPETUAL_SCALE_AUDIT.md)
- [`ORDER_TYPES_V11.md`](../ORDER_TYPES_V11.md)
- [`LIQUIDATION_AND_FUNDING.md`](../perp/LIQUIDATION_AND_FUNDING.md)
- [`MARK_PRICE.md`](../perp/MARK_PRICE.md)
- [`MATCH_RESULTS.md`](../MATCH_RESULTS.md)
- [`PERFORMANCE.md`](../PERFORMANCE.md)
- [`API.md`](../API.md)
- [`DEMO_ORDER_SYSTEM.md`](../DEMO_ORDER_SYSTEM.md)
- [`KUBERNETES_CONTROL_PLANE.md`](../KUBERNETES_CONTROL_PLANE.md)

### Public venue references (indicative)

- Deribit: settlement, IV-priced limit orders, linear USDC options and options data:
  <https://support.deribit.com/hc/en-us/articles/29734325712413-Settlement>,
  <https://support.deribit.com/hc/en-us/articles/25944754674333-Limit-order-Options>,
  <https://support.deribit.com/hc/en-us/articles/25944809696029-IV-Order-Options>,
  <https://support.deribit.com/hc/en-us/articles/31424932728093-Linear-USDC-Options>,
  <https://docs.deribit.com/articles/options-data-collection-best-practices>
- Binance Options introduction and RFQ:
  <https://www.binance.com/en-ZA/support/faq/detail/374321c9317c473480243365298b8706>,
  <https://www.binance.com/en/academy/articles/what-is-binance-options-rfq>,
  <https://www.binance.com/si-LK/support/faq/frequently-asked-questions-on-binance-options-rfq-6d3a80c6574f482eb45457eac64bbff6>
- OKX Options introduction and API:
  <https://www.okx.com/en-us/help/i-okx-options-introduction>,
  <https://www.okx.com/docs-v5/en/>
- Bybit Options and RFQ:
  <https://www.bybit.com/en/help-center/article/Introduction-to-Bybit-Options>,
  <https://www.bybit.com/en/help-center/article/FAQ-Bybit-RFQ>,
  <https://help.bybit.com/hc/en-us/articles/5551788321049-FAQ-Options-Trading>
- Cboe complex orders and crossing/auctions:
  <https://cboe.com/us/options/trading/complex_orders>,
  <https://cboe.com/document/tech-spec/content/technical-specifications/cboe-titanium-u.s.-options-complex-book-process/complex-order-auction-coa>,
  <https://cboe.com/en/markets/us/options/trading/crossing-orders>
- CME options on futures exercise/assignment, margin styles and block trades:
  <https://www.cmegroup.com/clearing/options-on-futures-the-exercise-and-assignment-process.html>,
  <https://www.cmegroup.com/education/articles-and-reports/a-primer-on-margining-styles-for-options.html>,
  <https://www.cmegroup.com/clearing/trading-practices/block-trades.html>
- IBKR order types, combinations and exercise/assignment:
  <https://www.interactivebrokers.com/en/trading/ordertypes.php>,
  <https://www.ibkrguides.com/traderworkstation/about-combination-orders.htm>,
  <https://interactivebrokers.com/support/faq/articles/41555456>

Public documentation is a design input, not a specification of this platform. Parameters must be
re-validated before listing any live contract.
