# Perpetual industry practice — competitive review and design implications

**Status:** research notes for [`PERPETUAL_DESIGN.md`](./PERPETUAL_DESIGN.md), 2026-12-05.
Public venue documentation changes; re-check parameters before implementation.

**Scope:** how the major perpetual venues handle mark/index price, funding, liquidation,
insurance/ADL, risk limits, margin accounts and read/scale architecture; what the current design
already matches; what to adopt; what not to copy; and which open decisions the competitive picture
changes.

**Method:** public exchange documentation and engineering docs, not private knowledge. The numbers
are the venues' published parameters at the time of writing; they are not guarantees.

---

## 1. Snapshot of the leaders

| Venue | Mark price | Funding | Liquidation / shortfall | Margin and risk | Architecture notes |
|---|---|---|---|---|---|
| **Binance USDⓈ-M** | `median(Price 1, Price 2, contract price)`. `Price 1 = index × (1 + last funding × time-to-funding / funding period)`; `Price 2 = index + 30 s moving average of (mid − index)` (30 s since 2025-09-18). Mark is used for PnL and liquidation, not execution. | `F = [P + clamp(I − P, ±0.05%)] / (8/N)`; `I = 0.01%` per 8 h; intervals can be 1/2/4/8 h; funding is peer-to-peer. | Liquidation at maintenance margin, then insurance fund, then ADL ranked by leverage/profitability when the fund's takeover capacity is exceeded. Bankruptcy price is the takeover price. | Risk-limit tiers by notional; isolated and cross; portfolio margin across spot/ USDⓈ-M/COIN-M with 350+ collateral assets; price-band (`PERCENT_PRICE`) filters. | Centralized matching + risk/clearing; public mark/index/funding/OI/ADL-risk streams. |
| **OKX** | `median(Price 1, Price 2, Price 3)`, then clamped to the contract's price limits. `Price 1 = index + basis EMA`; `Price 2 = median(best bid, best ask, last)`; `Price 3 = index × (1 + latest funding × time ratio)`. | `F = clamp[(P + clamp(I − P, ±0.05%)) / (8/N), cap, floor]`; `I = 0.01%`; 1/2/4/8 h supported. Funding fee = position value × rate. | Mark-triggered; partial reduction possible; security fund; ADL ranked by leveraged PnL%; no loss sharing (ADL instead). | Isolated and cross; portfolio margin; position tiers; price limits; ADL indicator 0–5. | Centralized risk engine; public security-fund and ADL-warning channels. |
| **Bybit** | `median(Price 1, Price 2, last traded price)`. `Price 1 = index × (1 + last funding × time/8)`; `Price 2 = index + 2.5 min moving average of (mid − index)`. Falls back to last price if index/basis is abnormal. | 8 h standard; 8 h interest + premium with a ±0.05% dampener; funding interval varies by contract. | Liquidation engine takes over at bankruptcy price; surplus goes to insurance; deficit is covered by insurance; ADL if depleted. Incremental/partial liquidation is standard behavior. | Risk-limit tiers by effective position value; one-way and hedge; isolated, cross and portfolio margin; price limits (BTC ±3%, others ±5%). | Centralized; grouped/isolated insurance pools; new-listing pool and portfolio pool (up to 9 correlated contracts) with drawdown-triggered ADL protection. |
| **Hyperliquid** | Mark is an EMA of the perp/oracle basis; mark and oracle update roughly every 3 s. Mark is used for margining, liquidation and TP/SL; oracle price for funding notional. | Paid **hourly** at 1/8 of the 8 h rate; premium sampled every 5 s and averaged over the hour; cap 0.5%/hour; impact-price premium. | Market orders to the book first; positions above 100k USDC are partially liquidated (20%) with a 30 s cooldown; below 2/3 of maintenance margin a backstop liquidator vault takes over; ADL is the final solvency guarantee. | Cross margin by default, isolated supported; maintenance margin is half of max-leverage initial margin; max leverage 3–40x by asset; portfolio margin across spot/perp. | HyperBFT; one order book per asset; all positions/margin in the clearinghouse; ~200k orders/s, median ~0.2 s end-to-end; on-chain liquidation/backstop. |
| **dYdX v4** | Oracle price is used for account value and liquidation; mark/fillable price uses oracle plus a bounded spread; liquidation orders are protocol-generated limit orders. | Funding is configurable by governance; premium sampled over an epoch, clamped; funding payments are on-chain. | Account value below maintenance margin; liquidation engine places a fillable-price order; insurance fund receives the penalty and covers shortfalls; deleveraging when accounts go negative or liquidations fail. | Cross margin by default; isolated markets have segregated collateral **and their own insurance fund**; subaccounts; leverage tiers; per-block liquidation limits. | Validators keep in-memory order books; ~1 s blocks; docs cite ~1,500 orders/s; on-chain state vs off-chain order book/indexer split. |
| **Deribit** | Mark price for equity/PnL; standard margin per position, portfolio margin uses a risk matrix/scenario stress. | Funding for perps; portfolio margin across futures/options/spot collateral. | **Incremental** liquidation: close part, re-check margin, stop if healthy; liquidation fee to insurance fund; socialized loss is the final fallback. | Standard vs portfolio margin; segregated vs cross collateral; subaccounts; risk limits. | Mature derivatives venue; risk engine separate from matching; portfolio margin is the premium product. |

Sources are listed in §9.

---

## 2. Common patterns

1. **Mark is a composite, never the last trade.** Every major venue combines an index with a
   bounded basis and often a median/clamp. The last traded price is one input at most; it is not the
   margin price. Liquidation is triggered on mark/index, not on the last print.
2. **Price bands are a first-class risk control.** Binance has `PERCENT_PRICE` order filters; OKX
   clamps the mark to price limits; Bybit has ±3%/±5% price limits. The purpose is to stop
   fat-finger and manipulation orders from printing an absurd last price that then feeds basis,
   funding or liquidation.
3. **Funding is a clamped, interval-normalized rate on notional.** The common formula is
   `premium + clamp(interest − premium, ±0.05%)`, divided by `8/N` for an N-hour interval. The
   standard interval is 8 h; 1/2/4 h are used for volatile or competitive contracts. Hyperliquid
   pays hourly at 1/8 of the 8 h rate.
4. **Liquidation is incremental and mark-triggered.** Deribit and Hyperliquid explicitly try a
   partial close, re-check margin, and stop if healthy. dYdX limits how much of a position or
   subaccount can be liquidated per block. Full liquidation is the fallback, not the first move.
5. **The shortfall waterfall is bankruptcy price → insurance fund → ADL or socialized loss.**
   Binance, OKX, Bybit and dYdX all use a bankruptcy/takeover price so the insurance fund absorbs
   the difference; ADL is the last resort. Deribit uses socialized loss if the insurance fund is
   depleted. The exact order is a policy decision, but the waterfall is universal.
6. **Insurance is pooled, not always per instrument.** Binance shares funds across groups of
   correlated contracts. Bybit has shared and isolated pools, plus a new-listing pool and a
   portfolio pool of up to 9 correlated contracts. dYdX isolated markets have their own fund. At
   1,000 symbols, per-instrument silos would be too thin; grouping is the industry answer.
7. **Risk limits are notional-tiered, and margin is checked again at fill.** Binance/Bybit/OKX
   lower maximum leverage as position value rises. Hyperliquid explicitly re-checks the resting
   side at match time because the oracle can move after the order was placed.
8. **Clearing/risk is separate from matching.** Binance/OKX/Bybit run a risk/liquidation engine
   around the matcher; Hyperliquid's order books reference the clearinghouse; dYdX has a subaccounts
   module and a liquidation engine around the order book. The matcher does not own positions.
9. **In-memory, deterministic, single total order.** Hyperliquid and dYdX both keep the order book
   in memory and derive state from a consensus-ordered log. That is the same shape as the engine +
   perp Raft log.
10. **Read paths are separated from the write path.** dYdX has an indexer that consumes on-chain
    and off-chain streams into Postgres/Redis and serves REST/WS. Hyperliquid exposes public and
    private streams. The trading state machine does not serve dashboards directly.
11. **Cross-product margin is table stakes at the top.** Binance Portfolio Margin, OKX portfolio
    margin, Bybit unified/portfolio margin, Deribit portfolio margin and Hyperliquid portfolio
    margin all let spot and derivatives collateral offset. This is the main competitive gap of a
    standalone perp ledger.
12. **Scale leaders list hundreds of contracts, not thousands of independent risk silos.**
    Hyperliquid reports ~200k orders/s in one consistent state; dYdX documents ~1,500 orders/s with
    ~1 s blocks. Neither shards a user's positions across cells. The 1,000–5,000-symbol scenario is
    a stress case, not the current market norm; it needs a supported ceiling and a listing gate.

---

## 3. What the current design already matches

- **Separate perp ledger from the matcher.** The engine matches; the perp ledger owns collateral,
  positions, margin, PnL, funding, liquidation and insurance. This mirrors the leaders' separation
  of matching from clearing/risk. Crucially, positions are **not** split from collateral/risk into
  another service: a fill and a liquidation decision share one ordered log, so the liquidation
  decision cannot race a fill. Mark ticks are observations, not log entries.
- **Mark used for margin/PnL/liquidation, not last price.** §6.4 already says this.
- **Cumulative funding index and periodic settlement.** O(1) accrual, zero-sum settlement; the same
  idea as the leaders' funding payments.
- **Store decisions, not observations.** The leaders compute mark/index off the matching path and
  publish it; they do not write every tick into the clearing log. What the clearing/risk layer
  persists is the **decision** (liquidation, TP/SL trigger, ADL, funding) with the mark/evidence and
  position/order version it used. Normal placements/fills carry no mark; an optional coarse
  checkpoint covers read/restart. D20 is the ledger-persistence version of that.
- **Isolated v1, cross later.** dYdX launched isolated markets for high-risk/new listings and
  supports cross elsewhere; isolated-first is a legitimate product scope.
- **One perp cell v1, user-range sharding later.** Hyperliquid/dYdX keep all positions in one
  consistent state; one cell avoids cross-cell fills and matches the leaders' atomicity.
- **Partial/full liquidation, insurance, ADL decision.** §6.4 and D8 already frame the waterfall.
- **Public/private market data.** Mark, index, funding, OI, liquidation and private position/PnL
  streams are already in the design.
- **In-memory deterministic apply and page batching.** The right shape for 100k fills/s and 1M
  positions, subject to the audit's memory/WAL budgets.

---

## 4. Gaps to adopt

| Area | Industry practice | Design change | Decision |
|---|---|---|---|
| **Mark formula** | Median of index+basis, funding-time basis and contract price; OKX additionally clamps to venue price limits. | Replace "index + bounded EMA basis" with a three-reference median and a **deviation/staleness halt**; publish the formula and parameters in `InstrumentSpec`. Do not clamp the mark to the tight order band (it can mask a real move); keep price bands on orders. | **D6** |
| **Decision log / replay** | Risk engines persist the liquidation/ADL decision and the mark/bankruptcy evidence used; mark ticks are observations, not clearing-log entries. | Store decisions, not observations: `decision_id`, `position_seq`/`order_seq`, mark/epoch, target volume and evidence; replay applies the stored decision, never a live mark. | **D20** |
| **Price bands** | Binance `PERCENT_PRICE`; OKX price limits; Bybit ±3%/±5%. | Add a per-instrument price band around mark/index; reject risk-increasing orders outside it before Raft; expose the band in the pretrade status. | **D6/D9** |
| **Funding intervals** | 8 h standard; 1/2/4/8 h supported; hourly on Hyperliquid (1/8 rate). | Make the interval an instrument parameter with `8/N` normalization; default 8 h, allow 1/2/4 h; stagger boundaries. | **D7** |
| **Funding notional** | Binance uses mark price; Hyperliquid uses oracle price; OKX/Bybit use mark. | Pick one and document it; do not mix. Recommendation: mark price for linear USDT, with the oracle/index available for audit. | **D7** |
| **Incremental liquidation** | Deribit/Hyperliquid partially close, re-check, stop if healthy; dYdX limits per-block liquidation. | First liquidation order is partial (target maintenance + buffer); only escalate to full/backstop if still unhealthy. Add the per-cell budget and cooldown. | **D8** |
| **Bankruptcy price / waterfall** | Take over at bankruptcy price; insurance gets surplus, covers deficit; ADL/socialized loss last. | Make bankruptcy price explicit in `Position`/liquidation records; book surplus/deficit to the insurance pool; ADL ranking by leveraged PnL. | **D8/D17** |
| **Insurance pooling** | Binance groups correlated contracts; Bybit shared/isolated/new-listing/portfolio pools (up to 9); dYdX isolated markets have own funds. | Replace one fund per instrument with `InsurancePoolId`; group correlated symbols; seed new listings; keep per-pool caps and drawdown triggers. | **D8/D17** |
| **ADL ranking and indicator** | Leveraged PnL% ranking; public 0–5 indicator / ADL-risk rating; notifications. | Add an ADL rank/indicator to private position data and a public risk feed; rank by leveraged PnL (profit × leverage, loss ÷ leverage). | **D8** |
| **Risk-limit tiers** | Notional-based leverage tiers; position/order limits; reduce-only only at the cap. | Make leverage tiers and notional caps first-class `InstrumentSpec`/risk parameters; enforce at placement and again at fill. | **D9/D10** |
| **Fill-time margin re-check** | Hyperliquid re-checks the resting side when the oracle moves. | Already added the page mark; make the apply rule explicit: a fill that breaches maintenance after the fill is immediately liquidation-eligible; a risk-increasing placement with a stale mark is rejected. | **D6/D10** |
| **Cross-product margin** | Binance/OKX/Bybit/Deribit/Hyperliquid offer portfolio/unified margin. | Keep separate accounts v1, but define the portfolio-margin aggregation path (spot + perp equity) and revisit D19 before pro/market-maker launch. | **D19** |
| **Subaccounts** | Leaders support subaccounts with separate risk; dYdX subaccounts are the unit of margin. | Align user-range cells with subaccounts: a subaccount's positions/collateral stay in one cell; the BFF routes by subaccount. | **D11/D19** |
| **Low-latency order gateway** | dYdX OEGS; Hyperliquid co-located consensus. | Treat the BFF/gateway as a latency-sensitive path, not a 1 Hz polling desk; add a direct write path and co-location guidance. | **D12/ops** |
| **Public risk feeds** | Mark/index/funding/OI/liquidation/ADL/insurance streams. | Add ADL rank, insurance-pool balance, liquidation history and funding countdown to the public/private feed contract. | **D14/API** |
| **Read path/indexer** | dYdX indexer; Hyperliquid public/private streams. | Keep the BFF/projection read-only and asynchronous; per-user keyed reads; no all-user clone. Already in §7.4/§8.3. | **D14** |

---

## 5. What not to copy

- **A fully on-chain order book / token consensus.** Hyperliquid and dYdX pay for decentralization
  with consensus and indexing complexity; this system already has a Raft engine and a permissioned
  deployment. Keep the engine and the perp ledger.
- **One insurance fund per symbol at 1,000 symbols.** The leaders group correlated contracts because
  per-symbol funds are thin. Copy the grouping, not the silo.
- **A 1 s mark entry per instrument in the ledger WAL.** The leaders publish marks continuously but
  do not put every tick in the clearing log. D20's off-ledger mark + decision-only mark commands +
  optional coarse checkpoint is the right adaptation.
- **Full cross/portfolio margin at launch.** It changes the entire risk, state and sharding design;
  isolated v1 is a valid scope, provided the portfolio path is designed before pro flow arrives.
- **A single global state at any cost.** Hyperliquid's 200k orders/s is impressive, but it is a
  different trust/deployment model. One perp cell + per-symbol engines is the right v1; shard by
  user range only when the measured budget requires it.
- **Last-trade liquidation triggers.** Every serious venue uses mark/index. Do not add a
  last-price liquidation shortcut.
- **A tight clamp of the mark itself.** OKX clamps the mark to venue price limits, but that is a
  venue-specific control; a tight clamp can hide a real index move and understate liquidation risk.
  Keep the median and use a deviation/staleness halt instead; apply price bands to orders.

---

## 6. Scale reality: hundreds vs thousands

The audit scenario is 1,000–5,000 symbols and ~1M positions. The public leaders operate at
**hundreds of contracts**, with grouped insurance and a single risk state per venue. That does not
invalidate the scenario; it changes the conclusion:

- **Most of 1,000 symbols will be thin.** Per-instrument risk indexes and marks are cheap when a
  symbol has few positions. The hot path is the few hundred active symbols, not 1,000 equal books.
- **Grouped insurance is mandatory at that breadth.** Per-instrument funds would be too thin for a
  correlated crash. Bybit's portfolio pool (up to 9 correlated contracts) and Binance's shared
  groups are the reference.
- **The supported ceiling must be explicit.** The control plane already targets ~2,000
  symbols/8,000 processes/100 packed shards (#24), but that scale is untested. Publish a tested
  ceiling and a listing gate; do not imply unlimited symbols.
- **One cell remains the v1 default at 1M positions.** Hyperliquid/dYdX keep one consistent state;
  the audit's one-cell recommendation is consistent with the leaders. User-range cells are the
  scale-out step, with the D21 router and cross-cell clearing.
- **The risk engine, not the matcher, is the scale bottleneck.** Mark scans, funding sweeps,
  liquidation bursts and per-user reads are the costs; the engine is per symbol and already
  sharded.

---

## 7. Competitive positioning and the open decisions

### D2 — isolated vs cross

The industry supports both; cross/portfolio is the default for professional flow. **Isolated v1 is
a valid launch scope, not a differentiator.** Keep D2 open, but plan the cross/portfolio state model
before market-maker onboarding; retrofitting it later is a state/sharding migration.

### D4 — USDT-only collateral

The leaders accept multi-asset collateral and portfolio margin. USDT-only is a deliberate v1
simplification; it narrows the addressable pro flow. Keep D4 open and document the collateral
extension path.

### D6 — mark/index

Adopt the three-reference median with a deviation/staleness guard and price bands on orders (do
not clamp the mark itself). This is the most directly transferable mechanism: it is simple,
deterministic and already proven at every major venue.

### D7 — funding

Adopt `8/N` interval normalization, 8 h default, 1/2/4 h optional, and choose mark vs oracle
notional explicitly. Hourly funding is a competitive feature for volatile contracts; it is cheap
with the cumulative index and chunked settlement, but it multiplies settlement events.

### D8 — liquidation, insurance, ADL

Adopt incremental liquidation, bankruptcy-price accounting, a grouped insurance pool and a
leveraged-PnL ADL ranking. Consider a backstop liquidator vault (Hyperliquid) as an alternative to
pure ADL for v1; it is a product/risk choice, not a requirement.

### D9/D10 — risk limits and reduce-only

Adopt notional-tiered leverage, position/order caps, price bands and fill-time re-checks. The
current design has the pieces; make them explicit parameters and tests.

### D19 — unified/portfolio margin

This is the **largest competitive gap**. Every top venue offers some form of cross-product margin.
The separate perp ledger can still win on release cadence and blast radius, but it needs either:
- a portfolio-margin aggregator that reads both ledgers and enforces a combined ratio, or
- a later unified ledger (the D19 fallback).

Do not launch a pro/market-maker product without a credible answer to "can I offset my spot and
perp collateral?"

### D20 — mark transport

Clarify the two cadences:
- **Live mark:** computed by the oracle/mark service every 1–3 s (industry range), published to
  market data and used by the risk worker.
- **Ledger persistence:** normal placements/fills carry **no mark**. Risk/trigger decisions
  (`StartLiquidation`, `TriggerPerpConditional`, `AdlDecision`) carry the mark and
  `position_seq`/`order_seq` they used; an optional 60 s `SetMarkCheckpoint` covers read/restart.
  The ledger stores decisions, not the tick stream.
This matches the leaders' "compute continuously, persist only what changes state" pattern.

### D21 — event routing

One cell + multi-target ingestor is the industry-consistent v1. The sequence→cell router and
two-posting/clearing protocol are the price of user-range sharding; keep them as the scale-out
contract, not the launch path.

---

## 8. Concrete design edits

The review is folded into [`PERPETUAL_DESIGN.md`](./PERPETUAL_DESIGN.md):

- §5.3/§6.4: **price-weighted funding index** (`I = Σ mark × rate`, quote per base) so `q × ΔI`
  is the funding notional; three-reference mark median with a deviation/staleness guard (price
  bands on orders, not on the mark); **decision log** for liquidation/TP-SL/ADL/funding, not mark
  ticks; grouped insurance; incremental liquidation and bankruptcy-price waterfall.
- §6.4.1/D20: live mark cadence vs ledger checkpoint clarified.
- §6.5.2/D21: one-cell/multi-target ingestor vs sharded router; no change to the scale-out model.
- §7.1: `InsurancePoolId`/pooled insurance, price-band/risk-limit parameters, ADL rank in private
  position state.
- §7.2: `SetRiskLimits` carries price band, leverage tiers, position caps; decision commands
  carry the mark, `position_seq`/`order_seq`, bankruptcy price and evidence.
- §7.3: fill-time margin re-check and price-band rejection are explicit.
- §8.3/§8.4: ADL/insurance/liquidation public feeds; low-latency gateway note.
- §10: D6/D7/D8/D9/D19/D20 updated with the industry reference.
- `TODO.md` #46c/#46d/#46f/#46g: formula, price bands, pooled insurance, ADL feed and the
  competitive benchmark.

---

## 9. Sources

Accessed 2026-12-05. Public documentation; parameters change.

- Binance, *What Are Mark Price and Price Index in USDⓈ-Margined Futures?*:
  https://www.binance.com/en/support/faq/detail/360033525071
- Binance, *Important Updates on Funding Rate Formula and Mark Price Calculation* (2025-09-18):
  https://www.binance.com/en/support/announcement/c00588a7e8504b3eb28d02a2da00530b
- Binance, *Introduction to Binance Futures Funding Rates*:
  https://www.binance.com/en/support/faq/introduction-to-binance-futures-funding-rates-360033525031
- Binance, *Introduction to Futures Insurance Funds*:
  https://www.binance.com/en/support/faq/detail/360033525371
- Binance, *What Is Auto-Deleveraging (ADL) and How Does It Work?*:
  https://www.binance.com/en/support/faq/detail/360033525471
- Binance, *Portfolio Margin*: https://www.binance.com/en/portfolio-margin
- Binance, *Public API Definitions* (PERCENT_PRICE, position side):
  https://developers.binance.com/en/docs/products/derivatives-trading-portfolio-margin/common-definition
- OKX, *How are the prices of on-chain perpetual futures determined?*:
  https://www.okx.com/en-us/help/how-are-the-prices-of-on-chain-perpetual-determined
- OKX, *Perpetual funding fee mechanism*:
  https://www.okx.com/help/iv-introduction-to-perpetual-swap-funding-fee
- OKX, *How do liquidation and ADL work for on-chain perpetuals?*:
  https://www.okx.com/en-us/help/how-do-liquidation-and-adl-work-for-onchain-perpetuals
- OKX, *Auto-Deleveraging: what it is and how it affects your positions*:
  https://www.okx.com/en-us/help/iv-introduction-to-auto-deleveraging-adl
- Bybit, *Mark Price (Perpetual and Expiry Contracts)*:
  https://www.bybit.com/en/help-center/article/Mark-Price-Calculation-Perpetual-Contracts
- Bybit, *Insurance Fund*: https://www.bybit.com/en/help-center/article/Insurance-Fund
- Bybit, *Auto-Deleveraging (ADL) Mechanism*:
  https://www.bybit.com/en/help-center/article/Auto-Deleveraging-ADL
- Bybit, *Risk Limit (Perpetual and Expiry Contracts)*:
  https://www.bybit.com/en/help-center/article/Risk-Limit-Perpetual-and-Expiry-Contracts
- Bybit, *Bankruptcy Price (Perpetual and Expiry Contracts)*:
  https://www.bybit.com/en/help-center/article/Bankruptcy-Price-Perpetual-and-Expiry-Contracts
- Bybit, *Contract Rules & Platform Answers* (price limits, funding, insurance, ADL):
  https://d.bybit.com/data/contract-rules?type=usdt
- Hyperliquid, *About Hyperliquid*: https://hyperliquid.gitbook.io/hyperliquid-docs/about-hyperliquid
- Hyperliquid, *Order book*: https://hyperliquid.gitbook.io/hyperliquid-docs/hypercore/order-book
- Hyperliquid, *Funding*: https://hyperliquid.gitbook.io/hyperliquid-docs/trading/funding
- Hyperliquid, *Liquidations*: https://hyperliquid.gitbook.io/hyperliquid-docs/trading/liquidations
- Hyperliquid, *Portfolio margin*:
  https://hyperliquid.gitbook.io/hyperliquid-docs/trading/portfolio-margin
- dYdX, *Intro to dYdX Chain Architecture*:
  https://docs.dydx.xyz/concepts/architecture/overview
- dYdX, *Liquidations*: https://docs.dydx.xyz/concepts/trading/liquidations
- dYdX, *Contract Loss Mechanisms*:
  https://docs.dydx.xyz/concepts/trading/contract-loss-mechanism
- dYdX, *Isolated Markets and Isolated Margin*:
  https://www.dydx.xyz/blog/introducing-isolated-markets-and-isolated-margin
- dYdX, *Onboarding FAQs* (throughput, block time):
  https://docs.dydx.xyz/concepts/onboarding-faqs
- dYdX, *Indexer Deep Dive*:
  https://docs.dydx.exchange/concepts-architecture/indexer
- Deribit, *Liquidations*:
  https://support.deribit.com/hc/en-us/articles/25944769313309-Liquidations
- Deribit, *Insurance Fund*:
  https://support.deribit.com/hc/en-us/articles/25944777576477-Insurance-Fund
- Deribit, *Portfolio Margin*:
  https://support.deribit.com/hc/en-us/articles/25944756247837-Portfolio-Margin
