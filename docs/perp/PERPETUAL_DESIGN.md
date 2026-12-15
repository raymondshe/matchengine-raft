# Perpetual trading and position management — design proposal

**Status:** design proposal; the foundation, the dispatcher/ingestor vertical slice, the
**#46d position/margin core** and the #46e lease/coalescing/multi-target hardening are implemented
in [`perp_ledger/`](../../perp_ledger/README.md)
(instruments, USDT collateral, perp intents/outbox, ordered engine-event apply, isolated position
margin, PnL, liquidation prices, a long/short per-instrument risk index, price-weighted funding
sweeps, insurance-pool registration, mark checkpoints, snapshots, gRPC, `perp-dispatcher` as sole
engine writer with replicated outbox leases and per-target engine-batch coalescing, and
`perp-ingestor` with one-process multi-target `PerpIngestorSet`). The order-system BFF carries both
spot and perp
targets in one process (`perpLedgerAddr`/`perpInstrument`/`perpTarget`), returns durable pending
perp intents and exposes perp account/positions/risk in `/demo/api/state`; the inline perp write is
only the `orderEntry: "inline"` migration fallback. Mark-based TP/SL decisions, the D21 sequence→cell
router and the #46b collateral bridge (`perp-bridge` with a durable transfer table and
reconciliation gate) are landed; the live mark-trigger worker (#46c), the funding producer and
liquidation/insurance/ADL with the engine-order ADL and bankruptcy-price backstop auction (#46f) are
also implemented, including the 100k drill and published latency SLO. The per-cell read
admission/weighted read budget (`perp_read_budget_*`) with bounded derived-index pages is
implemented (#46g P2 residual), and the control-plane `PerpLedgerService` CRD renders the budget
(`spec.readBudget`). Cross-margin/portfolio shortfall, dynamic premium curves, user-range
routing and deeper multi-voter scale drills remain. The V1 MVP launcher is `scripts/demo-perp-mvp.sh` (see
[`PERPETUAL_MVP.md`](./PERPETUAL_MVP.md)); it runs the whole stack and drives
spot→bridge→trade→position→withdraw end to end. **D1 is decided
(2026-12-05): a separate perp ledger**
owning perp collateral, positions, orders/outbox, funding and insurance, with a spot↔perp
collateral bridge. **D11 is decided (2026-12-05): user-range sharding**, aligned across the spot
ledger, perp ledger and order-system shards; the matching engine stays per symbol. The remaining
open decisions in §10 (D3–D10, D12–D17, D19–D20) gate the remaining slices. The scale audit for
thousands of symbols and ~1M positions is in
[`PERPETUAL_SCALE_AUDIT.md`](./PERPETUAL_SCALE_AUDIT.md); its P0 findings are folded into §6.4.1,
§6.5.2, §7.1, §7.4 and the work breakdown. The competitive review is in
[`PERPETUAL_INDUSTRY_NOTES.md`](./PERPETUAL_INDUSTRY_NOTES.md); its transferable practices are
folded into §6.4, §7.1–§7.3 and the D2/D4/D6–D9/D19–D21 decisions.

[![Perpetual architecture with HA design highlighted](perp-ha.png)](perp-ha.html)

*Interactive [architecture diagram](perp-ha.html) — HA modes are shown on each component.*

**D1 decision record:** the unified ledger is rejected for v1. It is the fallback only if a single
spot+perp margin account becomes a near-term hard requirement (D19). The position-only-over-spot-
collateral hybrid is rejected for production.

**D11 decision record:** the perp ledger scales by contiguous user-ID range, not by symbol. A user's
perp accounts, positions, orders, margin and risk stay in one cell; cross-symbol fills inside a cell
are atomic, while cross-cell fills use two idempotent postings and a clearing account. One cell is
used until the measured apply rate, memory or snapshot size requires sharding.

**Date:** 2026-12-05 (position/margin core updated 2026-12-06)

**Scope:** a perpetual-futures layer on the existing match engine, spot ledger, BFF, market-data and
control-plane stack, with an in-memory perp ledger for positions, margin and risk.

**Related:** [`FEE_DEDUCTION.md`](../spot/FEE_DEDUCTION.md), [`DEMO_ORDER_SYSTEM.md`](../DEMO_ORDER_SYSTEM.md),
[`IN_MEMORY_ASSET_MANAGEMENT.md`](../spot/IN_MEMORY_ASSET_MANAGEMENT.md),
[`LEDGER_SCALING.md`](../LEDGER_SCALING.md), [`ORDER_TYPES_V11.md`](../ORDER_TYPES_V11.md),
[`MATCH_RESULTS.md`](../MATCH_RESULTS.md), [`VOTER_SIZING.md`](../VOTER_SIZING.md).

---

## 1. Executive summary

The current stack is a **spot** system. The demo perpetual product is a labelled overlay: the BFF
selects a second engine, estimates initial margin and a quote fee, and sends an ordinary cash
order. The engine has no instrument kind, leverage, position, PnL, funding or liquidation; the BFF
keeps `{product, leverage}` in process memory. A perp target is not ledger-enforced: if it were
pointed at the spot ledger today, the ledger has no instrument/product concept and would treat the
fill as a spot base/quote delivery.

Recommended shape:

1. **Keep the match engine as the matcher.** For a linear USDT-margined contract, gross notional is
   `price × base_quantity` and quote fees already work. The engine does not need positions to match.
2. **Create a separate perp ledger Raft group that owns perp collateral, positions and risk** —
   not just positions. It is a derivatives ledger: perp accounts/holds, positions, perp orders and
   outbox, mark price, funding, liquidation and insurance. This keeps a fill atomic (position +
   perp collateral + fees + PnL in one state machine) **and** decouples perp releases from the spot
   ledger. The spot ledger remains the spot/custody ledger and is not on the perp fill path.
3. **Move USDT between the spot and perp ledgers through a small idempotent collateral bridge.**
   The spot ledger holds an escrow account; the perp ledger credits the user's perp account. The
   bridge is the only cross-ledger operation and is low-frequency compared with fills. A
   position-only service that leaves collateral in the spot ledger is rejected: it would need a
   cross-group handoff on every fill.
4. **Start narrow:** linear, USDT-margined, **isolated** margin, one-way position mode, USDT-only
   perp collateral. Cross margin, hedge mode, inverse, multi-collateral and unified spot/perp
   margin are later decisions.
5. **Keep the existing order saga inside the perp domain:** BFF → perp ledger `PlacePerpIntent`
   (reserve perp margin + intent + outbox, `202`) → perp dispatcher → engine → perp ingestor applies
   ordered fills to the perp ledger. Liquidation orders use the same outbox with a privileged key.
6. **Treat mark/index as an off-ledger risk input, not a replicated tick stream.** The mark
   service computes and publishes it; normal placements and fills carry **no mark**. Only a risk
   decision that changes position state carries the mark it used (`StartLiquidation` with
   `position_seq`/mark), funding carries its index, and an optional 60 s checkpoint supports
   restart/read freshness. The ledger orders commands, not marks; see §6.4.1. Funding uses a
   price-weighted cumulative index so position updates stay O(1).
7. **Design for a measured target, not a slogan.** Position updates are O(1) in-memory map
   operations; funding sweeps and risk scans are the aggregate work. The perp ledger can be co-located
   with the engine and oracles and optimized independently of the spot ledger. The design target is
   100k fills/s per cell, p99 amortized apply below 10 µs per fill (entry-level p99 recorded at the
   chosen page size), and 1M open positions; these are hypotheses to validate.

The largest decisions are not code-level: D1 position/collateral authority, D2 margin mode, D6
oracle/mark, D8 liquidation/shortfall, the mark WAL budget (D20), event routing/cross-cell fills
(D21) and the collateral bridge (§10).

---

## 2. D1 debate: separate perp ledger vs unified ledger

The request was to prefer a separate position Raft group so perp features can be released without
coupling to the spot ledger. That concern is valid. The design only works cleanly if the separate
group also owns **perp collateral**, not just positions.

### 2.1 The real boundary: who owns perp collateral?

A fill changes the maker and taker positions, fees, realized PnL and possibly the insurance fund.
There are three shapes:

- **Unified ledger:** spot balances + perp collateral + positions in one Raft group. Every fill is
  one atomic state-machine transition. Perp features are coupled to the spot ledger's wire,
  snapshot and release train.
- **Separate perp ledger + bridge:** the perp Raft group owns perp accounts, collateral, positions,
  orders/outbox, funding and risk. The spot ledger owns spot balances and a perp escrow account.
  A small bridge moves USDT between spot and perp. Every **fill** is atomic inside the perp group;
  the only cross-group operation is a low-frequency collateral transfer.
- **Position-only service over spot collateral:** positions live in a new Raft group, but margin
  and PnL remain in the spot ledger. Every fill needs a durable cross-group handoff (or 2PC),
  reconciliation, and two commits. This is not a release-decoupling win; it is a distributed
  transaction on the hot path and is **rejected** for production.

### 2.2 Long-term comparison

| Dimension | Unified ledger | **Separate perp ledger + bridge** | Position-only over spot collateral |
|---|---|---|---|
| Perp release cadence | Coupled to spot ledger wire/snapshot; every perp command/field forces a ledger release and all-voter upgrade | **Independent perp wire/snapshot; spot ledger untouched** | Independent position code, but fills still write the spot ledger |
| Fill atomicity | One state machine, atomic | **Atomic within the perp ledger** | Cross-group handoff/saga per fill |
| Hot-path latency | One extra state machine, but no bridge | **Perp ledger can sit next to the engine/oracle; spot ledger not on the fill path** | Extra handoff; two commits |
| Blast radius | A perp apply bug can affect spot state and the spot release train | **Perp bugs/OOM/rollouts do not touch spot balances** | Split failure domains, but a broken handoff blocks perp |
| Scaling | One ledger cell for spot+perp; perp state grows the spot ledger's snapshot/apply | **Perp ledger scales/snapshots independently; can co-locate with perp engine** | Position group scales, but collateral path does not |
| Cross-product margin (spot collateral backing perp) | Easy: one account | **Harder: collateral must be transferred or a portfolio-margin service added later** | Harder |
| Operational cost | One ledger to back up/restore/roll | **Two ledgers + bridge reconciliation** | Two ledgers + per-fill handoff |
| Migration risk | Spot ledger wire/snapshot bump; no mixed-version | **New service; spot ledger unchanged** | New service; spot ledger changes for the handoff |
| Regulatory/custody | Combined account view | **Segregated perp collateral; clearer custody boundary** | Combined |
| Verdict | Simpler for a small add-on or near-term unified margin | **Recommended for a perp-first product with independent releases** | Rejected for production |

### 2.3 Why release coupling is a real cost

The spot ledger's wire and snapshot versions are **not mixed-version compatible**. Every new ledger
command or state field is an all-voter upgrade. If perp commands live in the spot ledger, a perp
feature (new margin mode, funding field, liquidation command) forces:

- a spot-ledger wire/snapshot bump,
- a coordinated upgrade of every spot ledger voter,
- a new spot ledger release even when the spot product did not change,
- perp and spot rollback/rollback-drill coupling.

That is a direct hit to the perp team's release cadence and to spot availability. A separate perp
ledger can version its own wire/snapshot and roll independently. The engine API and the bridge
contract are the only stable interfaces.

### 2.4 Why a separate perp ledger is still atomic

The perp ledger owns the perp **accounts and margin holds**, not just a position table. A fill
posts, in one state-machine entry:

- the maker/taker position changes,
- the perp account available/held/margin changes,
- maker/taker fees,
- realized PnL and funding accrual,
- the insurance/funding/clearing accounts.

That is exactly the atomicity the unified ledger gives, scoped to the perp domain. The spot ledger
only sees a user transfer USDT to/from the perp escrow account; it does not see individual fills.

### 2.5 What the separate design costs

- **Bridge**: a durable, idempotent transfer path and reconciliation. It is off the fill path but
  must be correct; a stuck transfer strands collateral.
- **Two ledgers**: two backup/restore drills, two Raft groups, two wire/snapshot release trains,
  two alert sets. The control plane already renders multiple `LedgerService`s; a `PerpLedgerService`
  can reuse that pattern.
- **Duplicate plumbing**: accounts/holds/outbox are similar to the spot ledger. Start from the
  ledger crate's patterns and extract shared Raft/log/transport primitives rather than fork
  everything.
- **Cross-product margin**: a spot balance cannot automatically secure a perp position. If the
  business needs a single unified margin account across spot and perp, the unified ledger is
  simpler; otherwise a future portfolio-margin service can aggregate across the two ledgers.

### 2.6 Decision and conditions

**D1 is decided (2026-12-05): use the separate perp ledger** for a perp-first product that will
evolve independently. This is now an architecture requirement, not an open recommendation, with
these conditions:

1. The perp ledger owns **perp collateral, positions, orders/outbox, funding and insurance**.
2. The spot ledger is untouched; it only exposes an escrow account and a transfer primitive.
3. A dedicated bridge with idempotent transfer IDs and a reconciliation report is built before
   launch.
4. Cross-product/unified margin is explicitly out of v1 scope; if it becomes a near-term hard
   requirement, revisit D1 and the unified ledger.

Choose the unified ledger instead if the first release must support a single spot+perp margin
account, or if the perp product is a small add-on that will not justify a second ledger's
operational cost. **D1 is closed for v1; only D19 can reopen it.**

---

## 3. What exists and what is missing

| Area | Current behaviour | Perpetual need |
|---|---|---|
| Match engine | Per-symbol price-time book; limit/market/IOC/FOK/GTD/Day/post-only/iceberg/stop/trailing/peg/STP; exact 18-decimal fills and fees; event stream. No accounts or margin. | Match linear perp orders. Add instrument metadata at the edge or a perp target registry; no position logic in the matcher for v1. |
| Spot ledger | Accounts, holds, spot `PlaceIntent`, order intents/outbox, `ApplyEngineEvents`, cash settlement, outbox leases, snapshots v6, wire v6. | Remains the spot/custody ledger; add an escrow account and transfer support for the bridge. No perp commands. |
| Perp ledger (new) | Does not exist. | In-memory accounts/holds, positions, perp orders/outbox, margin, PnL, funding, liquidation, insurance, mark price; own Raft/wire/snapshot. |
| BFF | Stateless order desk. `Product::Perpetual` is a demo overlay: leverage/margin estimate only; metadata in process memory; no enforcement. | Perp ledger-backed intents, positions, margin, PnL, funding, liquidation price and risk API; spot/perp wallet transfer; no demo-only state. |
| Dispatcher | Single engine writer per target; claims outbox, sends `Place`/`Cancel`/`Amend`, binds/rejects. | A perp dispatcher (same pattern, perp ledger client) for perp orders and privileged liquidation orders. |
| Ingestor | Applies ordered engine events to the spot ledger; close-only gate on bad cursors. | A perp ingestor applies fills to the perp ledger; realize PnL, fees and funding; trigger liquidation checks. |
| Market data | Trades, book, BBO, depth, 1s/1m bars, leader gate, WS service. | Index price, mark price, premium/funding rate, predicted funding, liquidation/ADL feed, position/PnL private streams. |
| Control plane | `SymbolShard`, `LedgerService`, `MarketDataService`, `OrderSystem`, `TradingTerminal`, etc. | `PerpLedgerService`/perp market CRD, bridge workload, oracle/mark service, risk parameters and dashboards. |
| Tests/ops | Spot replay, WAL/snapshot, failover, ingestion, liquidation absent. | Perp-ledger replay, bridge/reconciliation, mark/funding simulation, oracle failure, liquidation cascade, insurance depletion, ADL drills. |

The existing perp demo is explicitly **not** a position system
(`docs/DEMO_ORDER_SYSTEM.md` §perpetual overlay): no contract multiplier, funding, PnL,
maintenance margin, liquidation, cross/isolated position management, or third-asset settlement. This
document replaces that overlay rather than extending its in-process metadata.

---

## 4. Recommended v1 scope

| Dimension | v1 recommendation | Deferred |
|---|---|---|
| Contract | Linear, USDT-margined perpetual; base quantity (no contract multiplier); settlement = quote = USDT. | Inverse/coin-margined, quanto, futures/options, contract multiplier. |
| Margin | **Isolated** per position; perp initial margin held in the perp ledger. | Cross/portfolio margin. |
| Position mode | **One-way** net position per user/instrument. | Hedge mode (separate long/short). |
| Collateral | USDT only; spot and perp accounts are separate; move USDT through the bridge. | USDC/multi-collateral, unified spot/perp margin. |
| Leverage | Tiered, configurable; launch range to be decided (demo allows 1–100; a production cap is likely lower). | Portfolio-based leverage. |
| Funding | 8h default, 1/2/4h configurable with `8/N` normalization; premium index, cap, cumulative funding index, explicit mark/index notional basis. | Dynamic interest-rate curves, governance-set per-market schedules. |
| Liquidation | Mark-price trigger, incremental partial then full, IOC/market reduce-only, bankruptcy-price take-over, liquidation fee to a grouped insurance pool; ADL or a defined socialized-loss fallback for production. | Cross-margin liquidation, auction mechanisms. |
| Order types | Reuse existing limit/market/IOC/FOK/GTD/Day/post-only/stop/trailing/peg/STP where applicable; add reduce-only. | Options-style/TP-SL bracket engine (can reuse stops initially). |
| Oracle | Multiple independent index sources, three-reference mark median, 1–3 s live cadence, staleness/deviation guards; normal orders/fills carry no mark, risk/trigger decisions carry the mark, optional coarse checkpoint; price bands on orders. | Decentralized oracle network. |
| Deployment | New perp ledger service + bridge + oracle; perp dispatcher/ingestor; spot ledger unchanged. | Unified ledger (only if unified margin becomes a hard requirement). |

The first production milestone is not "all derivatives". It is **one linear isolated perpetual
market with a complete liquidation/insurance path and a working collateral bridge**.

**Competitive context.** The leaders converge on a small set of mechanics:

- a **composite mark** (index + bounded basis, median with the contract price) plus a
  deviation/staleness guard, used for PnL/liquidation, never the last trade;
- **clamped, interval-normalized funding** (8 h default, 1/2/4 h variants, hourly at 1/8 on
  Hyperliquid);
- **incremental liquidation** at a bankruptcy price, then a **grouped insurance pool**, then ADL or
  a defined socialized-loss fallback;
- **notional risk tiers, position caps and price bands**, with margin re-checked at fill;
- **cross/portfolio margin** as the premium product, and **one consistent risk state** per venue
  (Hyperliquid/dYdX) rather than per-user shards.

Every major venue (Binance, OKX, Bybit, Deribit, Hyperliquid) offers cross or portfolio margin, and
all of them use the bankruptcy/insurance/ADL waterfall. Isolated v1 is a valid scope choice, not a
differentiator; the main competitive gap of the separate perp ledger is cross-product margin
(D19). See [`PERPETUAL_INDUSTRY_NOTES.md`](./PERPETUAL_INDUSTRY_NOTES.md) for the venue-by-venue
comparison and sources.

---

## 5. Domain model

### 5.1 Instrument

`InstrumentSpec` is replicated configuration in the perp ledger and control plane (the engine keeps
its symbol/precision config):

```rust
struct InstrumentSpec {
    instrument_id: u32,
    kind: InstrumentKind,              // LinearPerpetual for v1
    base_asset: AssetId,               // BTC
    quote_asset: AssetId,              // USDT
    settlement_asset: AssetId,         // USDT
    contract_multiplier: Fixed,        // 1 for base-quantity linear v1
    price_tick: Fixed,
    qty_step: Fixed,
    max_leverage: u32,
    margin_tiers: Vec<MarginTier>,     // notional -> max leverage/IMR/MMR
    funding_interval_ms: u64,
    funding_notional: FundingNotional, // Mark | Index; explicit, never mixed
    funding_rate_cap: Fixed,
    interest_rate: Fixed,
    liquidation_fee_rate: Fixed,
    maker_fee_rate: Fixed,
    taker_fee_rate: Fixed,
    max_position: Fixed,
    max_order: Fixed,
    price_band_bps: u32,
    insurance_pool: InsurancePoolId, // grouped, correlated instruments
    oracle: OracleSpec,
}

struct OracleSpec {
    sources: Vec<OracleSource>,        // id, endpoint/weight, health policy
    max_age_ms: u64,
    max_deviation_bps: u32,
    basis_halflife_ms: u64,
}
```

`MarginTier { max_notional, max_leverage, maintenance_margin_rate }`. A tier is selected by the
position's notional at the mark price; the worst-case tier for an order is used for pre-trade
margin. `FundingNotional` is `Mark` or `Index`; the funding fee uses the chosen basis. An
`InsurancePoolId` groups correlated instruments into one insurance pool (D8/D17), so a thin new
listing does not need a standalone fund.

### 5.2 Position

For v1 one-way mode:

```rust
struct Position {
    user: UserId,
    instrument: InstrumentId,
    size: Fixed,              // signed: positive long, negative short
    entry_price: Fixed,       // average entry
    margin: Fixed,            // isolated USDT allocated
    realized_pnl: Fixed,      // cumulative, settled to perp collateral
    funding_index: Fixed,     // last cumulative funding index applied
    liquidation_price: Fixed,
    state: PositionState,     // Open | Liquidating | Closed
    opened_seq: u64,
    updated_seq: u64,
}
```

The perp ledger has its own `(owner, asset, bucket)` accounts with `available` and `held`; the
isolated position margin is a hold in that perp account. On close, the hold is released and realized
PnL/fees settle inside the perp ledger. The spot ledger only holds the escrow balance backing the
aggregate perp collateral.

### 5.3 Core equations (linear, isolated)

Let `q` be the position size in base units, `P` the entry price, `M` the isolated margin, `F` the
accrued funding (positive = paid by the position), and `mmr` the maintenance-margin rate.

- Notional: `N = mark × q`.
- Unrealized PnL: long `(mark − P) × q`; short `(P − mark) × q`.
- Equity: `E = M + unrealized_pnl − F` (fees are already debited from perp collateral when charged).
- Maintenance margin: `MM = mark × q × mmr`.
- Margin ratio / health: `health = E / MM` (or `E − MM`); liquidate at `health <= 1`.
- Initial margin for a new/increased position: `IM = notional / leverage` plus a fee buffer,
  rounded up to the settlement precision.
- Funding: a **price-weighted cumulative index** `I` per instrument, in quote per base
  (`I_t = Σ mark_s × rate_s` over settlements, the industry `notional × rate` form). Then
  `funding = q × (I_now − I_entry)` is quote; positive funding is paid by longs to shorts. A pure
  rate index applied to base quantity would be unit-wrong. Each position records its last
  cash-settlement index; a periodic bounded `SettleFundingChunk` sweep books the zero-sum transfer
  (funding pool nets rounding residue) and advances the index. A position touched between
  intervals only accrues; it is not charged twice.
- Liquidation price (isolated, ignoring fee buffer):
  - long: `P_liq = (P × q − M + F) / (q × (1 − mmr))`
  - short: `P_liq = (M + P × q − F) / (q × (1 + mmr))`
- Bankruptcy price: price at which `E = 0`; a liquidation fill worse than bankruptcy creates a
  shortfall covered by the insurance fund (or ADL/clawback if the fund is insufficient).
- Liquidation fee: charged on the closed notional and credited to the insurance fund.

All values use the existing 18-decimal `Fixed` type. Margin and freezes round **up**; realized PnL
and funding use exact signed arithmetic and are validated against a reference model. The
implementation must use checked `i128` operations; an overflow is a rejected command/page, never a
wrapped balance.

A flip in one fill realizes the closed quantity at the fill price and opens the residual at that
same price; it never carries the old entry price onto the new side.

### 5.4 Accounting counterparties

A perpetual does not deliver the notional on each fill; it moves margin, fees, funding and realized
PnL. The perp ledger therefore needs explicit counterparty accounts:

- a per-instrument **clearing/position-pool account** for realized PnL and mark-to-market
  settlement,
- a **funding pool** (zero-sum long/short transfers, with rounding residue to the insurance fund),
- the **fee account** (maker/taker fees) and the **insurance fund**,
- the perp **escrow/backing account** in the spot ledger (one per settlement asset/cell).

Every perp position cash flow posts against one of these accounts so each asset's postings still
sum to zero. The exact chart — one clearing account per instrument vs one per cell, and whether the
funding pool is separate — is **D17**.

---

## 6. Architecture: separate perp ledger

### 6.1 Components

```
 BFF / gateway
   ├── spot routes ───────────────► spot ledger (unchanged)
   ├── perp routes ───────────────► perp ledger Raft group (new)
   └── collateral transfer ───────► bridge (spot escrow ⇄ perp account)

 Perp ledger (one cell, 3 or 5 voters)
   ├── perp accounts + holds
   ├── positions + margin + PnL + funding + risk index
   ├── perp orders + outbox
   ├── instrument/target registry
   ├── mark price / funding state / insurance fund
   └── outbox ──► perp dispatcher ──► match engine (per symbol)
                                      │ fills / lifecycle events
                                      ▼
                                 perp ingestor ──► ApplyPerpEvents (same perp Raft log)

 Mark/index service ──live mark (1–3 s)──► risk worker + market data
 Liquidation worker ◄─risk index─────┘
        └── StartLiquidation(mark, position_seq) ──► perp ledger
 Funding timer ──SettleFundingChunk──► perp ledger
 Optional mark checkpoint (60 s) ──────► perp ledger (read/backstop)

 Bridge: spot user ──Transfer──► spot perp-escrow ──credit──► perp user
         perp user ──debit──► spot perp-escrow ──Transfer──► spot user
```

The engine remains the only matcher. The **perp ledger** is the only place that owns perp balances,
positions and risk. The spot ledger owns spot balances and the escrow backing perp collateral. The
BFF never keeps authoritative position state.

### 6.2 Order lifecycle

1. BFF validates the perp ticket and reads the instrument spec, mark price and perp account risk.
   The read may be served by a perp-ledger follower with a `min_seq` barrier; the write goes to the
   perp leader.
2. `PlacePerpIntent` on the perp ledger atomically:
   - selects the margin tier at the current mark (worst case for the order price),
   - reserves initial margin + worst-case non-negative fee in the perp account,
   - records a `PerpOrderIntent` (leverage, margin mode, position side, reduce-only, engine order),
   - appends the submit-outbox record.
   The BFF returns `202` with the intent id when ledger-only entry is used.
3. The perp dispatcher sends a normal engine `Place` with the deterministic `intent:<id>` key, then
   binds/rejects the intent in the perp ledger.
4. Engine fills stream into the perp ingestor; the perp ledger applies `ApplyPerpEvents`:
   - recognizes open/increase/reduce/close from the signed order side and position state,
   - updates entry price/size, realized PnL, fees, funding accrual and perp margin,
   - recomputes the liquidation price and risk index.
5. Cancel/amend/expiry release the unfilled perp margin hold (and reduce-only reservation).
6. The BFF's status route polls the perp intent/position; no fill is inferred from engine state
   alone.

The saga is the same as the spot one, but inside the perp domain: the perp reservation is the
durable source of truth, the engine call is idempotent, and the perp bind is idempotent. The spot
ledger is not in this path.

### 6.3 Reduce-only and open-order exposure

Reduce-only must not flip a position. Two choices:

- **Risk-layer reservation (v1):** the perp ledger reserves the position size for reduce-only
  orders (separate from the margin hold), decrements on fills and releases on cancel. The engine
  sees a normal order; the perp dispatcher/ingestor enforce the reservation. A race with an
  increase-side fill is resolved by re-checking on every fill and cancelling/reducing outstanding
  reduce-only orders.
- **Engine-aware flag:** add `reduce_only`/position-side metadata to the engine `Order` and enforce
  in the matcher. Stronger, but a wire/snapshot change to the engine and a per-symbol position
  dependency.

The reservation model is recommended for v1 because it keeps the matcher unchanged. It becomes a
problem only if a position can be increased and reduced concurrently at high rate; the reservation
must cover both open orders and the current position. This is decision **D10**.

### 6.4 Mark price, funding and liquidation

- **Index price:** robust aggregate of independent external sources (trimmed median, outlier
  rejection), with source health and deviation limits.
- **Mark price:** a composite, not the last trade. Compute three references and take the median:
  - `Price 1 = index + EMA((best_bid + best_ask) / 2 − index)` (smoothed basis);
  - `Price 2 = index × (1 + last_funding_rate × time_to_funding / funding_interval)`
    (funding-time basis);
  - `Price 3 = median(best_bid, best_ask, last_trade)` (contract reference).
  `mark = median(Price 1, Price 2, Price 3)`. This is the Binance/OKX/Bybit core; it resists a
  single manipulated print. **Do not clamp the mark itself to the tight order price band** — a
  clamp can mask a real index move and understate liquidation risk. OKX clamps the mark to its
  venue price limits; we instead use the median plus the D6 deviation/staleness halt. Price bands
  apply to orders, not to the mark. The live mark is computed by the oracle/mark service every
  1–3 s and published; the ledger records only the marks carried by risk/trigger decisions
  (liquidation, TP/SL, ADL) and an optional checkpoint (D20). Normal fills/placements carry no mark.
- **Price band:** `InstrumentSpec.price_band_bps` is enforced by the gateway/risk service on
  risk-increasing limit orders (reject outside `mark ± band`) and on market-order slippage before
  submission; the ledger's checkpoint is a backstop. This is the Binance `PERCENT_PRICE` / OKX
  price-limit / Bybit ±3–5% control.
- **Staleness:** reject risk-increasing orders when the mark is stale or sources diverge; define
  whether liquidation uses the last good mark or pauses. This is **D6**.
- **Listing gate:** an instrument is enabled only when the configured minimum number of independent
  index sources is healthy. Thousands of symbols do not all qualify for a robust mark; engine
  capacity alone is not a reason to list one.
- **Funding:** premium index from mid/index, clamped by cap and interest rate; one cumulative
  funding index per instrument, **price-weighted in quote per base** so `q × ΔI` is the funding
  notional (never a pure rate times base quantity). Support 1/2/4/8 h intervals with the industry
  `8/N` normalization (8 h default), and make the funding notional basis explicit (`mark` or
  `index`) in
  `InstrumentSpec`; do not mix them. Each position records the index of its last cash settlement; its
  accrued funding is `q × (current_index − last_settled_index)` and is reflected in equity. A
  periodic, bounded `SettleFundingChunk` sweep books the zero-sum transfer (funding pool nets
  rounding residue), then advances `last_settled_index`; the sweep is resumable and never one entry
  over every position. Interval, cap and settlement timing are **D7**; stagger boundaries across
  instruments so 1,000 settlements do not arrive in one burst.
- **Liquidation:** the perp ledger maintains a **per-instrument** risk index of isolated positions
  keyed by liquidation price. A leader-side scanner (or a separate worker that proposes a replicated
  `StartLiquidation`) queries only the instrument being marked and finds longs with
  `mark <= liq_price` and shorts with `mark >= liq_price`. One active liquidation `decision_id` per
  position makes duplicate proposals idempotent.
  Emit an **incremental** IOC/market reduce-only liquidation first (target maintenance + buffer);
  re-check after the fill and stop if healthy, escalating to full/backstop only if still
  under-margined. This is the Deribit/Hyperliquid/dYdX pattern and reduces market impact. See
  §6.4.3 for the worker lifecycle, freshness contract, idempotency and failover details.
- **Liquidation waterfall:** take over at the **bankruptcy price**; surplus goes to the insurance
  pool, a deficit is covered by the pool, and ADL (ranked by leveraged PnL) or a defined socialized
  loss is the last resort. **D8** fixes partial vs full, the bankruptcy-price formula, the ADL
  ranking and the fallback. Insurance is **pooled** (`InsurancePoolId`), not one silo per
  instrument: group correlated symbols, seed new listings, and keep per-pool caps/drawdown
  triggers. This is how Binance/Bybit keep broad symbol lists viable (dYdX uses per-isolated-market
  funds for high-risk listings); per-instrument funds would be too thin for a correlated crash.
  **Implemented v1 auction (2026-12-07):** `StartLiquidationAuction` pairs the liquidation IOC with
  reduce-only engine ADL orders at the bankruptcy price and an insurance-vault backstop order for
  the residual; the counterparties' foregone profit absorbs the deficit. The insurance/margin
  clawback/socialized-loss waterfall remains the unfilled-auction fallback. See
  [`LIQUIDATION_AND_FUNDING.md`](./LIQUIDATION_AND_FUNDING.md).

#### 6.4.1 Mark transport and WAL budget

Mark is a continuously observed **risk input**, not a transaction. It has no meaningful causal
order relative to a fill: the live mark is an estimate that changes every second, and a fill is a
fact produced by the matcher. The ledger should not try to order mark ticks with match events.

What the ledger must preserve is determinism: every replica applies the same state transition.
That does **not** require a mark on every order or fill. A normal fill is fully determined by its
price, volume, fees and the position it changes; unrealized PnL and maintenance health are
mark-based **risk calculations**, not part of the fill transition. Those calculations belong to the
risk service, which reads the live mark and proposes a liquidation command when needed.

Recommended model (D20):

- **The live mark stays off-ledger.** The oracle/mark service computes it every 1–3 s and publishes
  it to market data and the risk worker. No mark tick becomes a Raft entry, a WAL append or a
  retained record.
- **Normal placements and fills carry no mark.** `PlacePerpIntent` holds initial margin from the
  order price/leverage and the account's available collateral; `ApplyPerpEvents` applies fill
  price/volume/fees. The gateway/risk service enforces the live-mark price band; the ledger's last
  checkpoint is a backstop, not a per-order input.
- **Only risk/trigger decisions carry the mark they used.** `StartLiquidation`,
  `TriggerPerpConditional` and `AdlDecision` carry `mark_epoch`/`mark` (plus `position_seq` or
  `order_seq`). They are the durable record of the decision. If the position/order changed since
  that observation, the ledger rejects the command and the worker re-reads and retries. This is the
  only mark-vs-fill ordering that matters, and it is a command-ordering problem, not a mark-tick
  stream.
- **Funding carries its index, not a mark.** `SettleFundingChunk` carries the price-weighted
  funding index (the mark used at settlement is already embedded in the index).
- **An optional coarse checkpoint** (`SetMarkCheckpoint`, default 60 s) keeps a latest mark per
  instrument for restart/read freshness and a backstop price-band check. An accepted decision with
  a newer epoch also advances this checkpoint. It is not a feed, not ordered with fills, and can be
  disabled if every read path supplies a live mark.
- **No per-tick ordering claim.** The perp ledger log orders **commands** (fills, liquidations,
  funding, checkpoints); it does not claim that a mark sample causally precedes a fill. A
  decision command carries the mark it used; a fill does not.

WAL budget:

| Item | Mark bytes |
|---|---:|
| Normal placement / fill | **0** |
| Risk/trigger decision (liquidation, TP/SL, ADL) | one mark + evidence (rare) |
| Funding chunk | index/rate (already required) |
| Optional 60 s checkpoint, 1,000 symbols | ~86 MB/day/voter |

This removes the per-order/per-fill mark overhead entirely. The earlier 1 s `SetMarkPrices` batch
(≈5.2 GB/day/voter at 1,000 symbols) and the per-order mark payload are both gone. The live mark can
update every second without touching the WAL.

#### 6.4.2 Store decisions, not observations

A mark tick is an **observation**; a liquidation, take-profit, stop-loss or ADL action is a
**decision**. The ledger does not store observations. It stores decisions and their executions,
because those are what change clearing/asset state and must replay deterministically.

| Layer | Example | In the perp log? | Replayed? |
|---|---|---|---|
| Observation | mark/index tick, BBO sample | No | No |
| Decision | liquidate, TP/SL trigger, ADL, funding settlement | **Yes**, with the mark/evidence used | **Yes**, as a command |
| Execution | engine order/fill, liquidation fill | Yes (outbox + fill) | Yes |
| Clearing | position, collateral, fee, PnL, insurance postings | Yes (derived by apply) | Yes |

Every decision record carries:

- a deterministic `decision_id` (idempotency across retries);
- the instrument and position/order, plus the `position_seq`/`order_seq` it was based on;
- the `mark_epoch` and `mark` used (or the funding index for a funding decision);
- the action (`Liquidate`, `TakeProfit`, `StopLoss`, `Adl`, `SettleFunding`);
- target volume/price, reason and evidence.

Apply rules:

- `apply` never re-evaluates a decision against a live mark. It applies the **stored** decision.
- If `position_seq`/`order_seq` no longer matches, or `mark_epoch` is older than the ledger's
  last mark epoch (checkpoint or accepted decision; unless a newer attestation is supplied), the
  decision is rejected as stale; the risk/trigger service re-reads and submits a new decision.
- A decision is idempotent by `decision_id`; a duplicate submission is ignored. The decision
  producer is **single-writer per position/instrument shard** (lease/leader), and `decision_id` is
  deterministic from `(instrument, position_seq/order_seq, action, mark_epoch)` so a retry cannot
  double-liquidate. Do not run active-active risk writers for the same position.
- The decision and its outbox record are created in the same apply, so a crash after the log entry
  cannot lose the intended execution; the fill and clearing postings follow in the same log. Replay
  follows the same order and produces the same state hash.
- The decision record is the audit trail. Raw mark ticks are not; they live in market data/archive.
- Replay applies the decision, its outbox/execution and the resulting clearing postings; it never
  re-derives the decision from a live mark. A decision that directly changes balances (ADL,
  funding) carries the deterministic inputs/postings, not just a mark. This is what makes the
  ledger the source of truth for clearing and asset changes. These are **perp-ledger** postings;
  they do not move spot assets. Only the collateral bridge moves USDT between ledgers.

**Conditional orders.**

- The engine's stop orders trigger on `last_trade_price` and are already deterministic in the
  engine log.
- A **mark-price** take-profit/stop-loss is a perp-layer decision: the trigger service watches the
  live mark, pages `GetTriggerable(instrument, mark)` and submits `TriggerPerpConditional` with
  `mark_epoch`/`mark`/`position_seq`. The ledger logs the trigger, then the outbox places/cancels
  the order. A trigger service must never send an untracked engine order.
- If both sources are offered, label the trigger source (`last` vs `mark`) on the order/decision.
  Do not silently change the trigger source.

This is the rule that reconciles the two requirements: **mark ticks are not transactional, but
risk decisions are.** The WAL cost is proportional to decisions/executions, not to mark ticks.

#### 6.4.3 Liquidation worker: lifecycle, ownership and failure handling

**Status.** The full workflow is implemented (#46f): `perp-liquidator`/`StartLiquidationAuction`,
bankruptcy-price settlement, the grouped insurance pool, engine-order ADL, the insurance-vault
backstop, the margin-clawback/socialized-loss fallback, the 100k drill and the published latency
SLO. D6 is the Binance-index MVP mark and D8 is the waterfall recorded in §10. Cross-margin and
dynamic curves remain later policy slices.

**Responsibility boundary.** The liquidation worker is a **proposer**, not the position owner. It
reads the live mark and a bounded page of ledger risk state, decides whether a position should be
liquidated, and submits a replicated decision. The perp ledger remains the only authority for the
position, margin, risk index, insurance pool and the resulting postings. The worker never keeps a
second authoritative position table, never writes the engine directly, and never applies a mark to
state outside a ledger command.

**Inputs and freshness contract.**

- The mark service publishes `{instrument, mark_epoch, mark, index, timestamp_ms, source_health}`.
  The worker rejects a candidate when the mark is older than the configured maximum, when source
  health/quorum is below the listing gate, or when the three references diverge beyond the D6
  threshold. It never uses the last trade as a liquidation trigger.
- The ledger exposes `GetLiquidatable(instrument, mark, cursor, limit)`, backed by the
  per-instrument risk index: longs are candidates when `mark <= liquidation_price`, shorts when
  `mark >= liquidation_price`. The index is bounded and lazily deleted, so a scan costs
  `O(liquidatable + log n_instrument)` rather than scanning all 1M positions.
- For each candidate the worker reads the current `PositionRisk`: signed size, entry price, isolated
  margin, equity, unrealized PnL, maintenance margin, health, liquidation price, ADL rank,
  `position_seq` and any reduce-only reservations. It also reads the instrument's risk limits,
  maintenance-margin tiers, liquidation fee, price band, insurance pool and the cell's liquidation
  budget.
- The mark is an **observation**, not a ledger transaction. A scan may see a newer candidate than
  the mark service or a position changed by a fill; the decision command carries the exact
  `mark_epoch` and `position_seq` it used, and the ledger rejects it if either is stale.

**Scan and prioritisation.**

1. Take the current mark and a bounded page from each active instrument's risk index.
2. Drop terminal/zero positions, positions already in an open liquidation decision, and candidates
   whose reservation/order state means a reduce-only order is already closing the position.
3. Recompute health from current `equity / maintenance_margin`; rank by lowest health first, then
   by ADL rank and position age. Size/notional is a tie-breaker, not the primary ordering.
4. Respect the per-cell budget: a maximum number of new decisions per tick, a maximum notional in
   flight, and a maximum number of engine orders per interval. A mass-mark move must queue work,
   not create an unbounded command burst.
5. Skip the instrument entirely if its mark is stale/divergent or its market is in a close-only or
   halt state. A stale mark must not silently move to the next instrument with an old price.

**Decision and command lifecycle.**

1. The worker builds a `LiquidationProposal` with `decision_id =
   hash(instrument, position_seq, action, mark_epoch)`, target volume, target health, bankruptcy
   price, reason and evidence. A re-decision after a partial fill uses the new `position_seq`, so it
   gets a new id; retries of the same decision keep the same id.
2. It submits `StartLiquidation { decision_id, position, position_seq, target_volume, mark_epoch,
   mark, bankruptcy_price, evidence }` to the perp leader. `apply` checks the mark epoch, the
   position sequence, the instrument risk limits, the price band/backstop and the decision's
   deterministic id. A stale or duplicate decision is rejected/ignored; the worker re-reads and
   either submits a new decision or stops.
3. The ledger creates the decision record and its outbox record in the same apply. A crash after
   the log append cannot lose the intended execution: the dispatcher's replicated claim/lease
   resumes it, and the deterministic engine key prevents a second unconditional order.
4. The dispatcher places an IOC/market **reduce-only** order with a deterministic
   `liq:<decision_id>` key. The existing ordered fill path applies the fill to the position; the
   decision record links the outbox, engine sequence and fill. The target command set also lists
   `ApplyLiquidationFill`/`CompleteLiquidation` for explicit decision accounting; whichever form is
   used, the fill, fees and clearing postings stay in the same perp Raft log.
5. After every partial fill the worker re-reads health at the latest fresh mark. If the position is
   above the target-health buffer it stops; otherwise it escalates to a full/backstop liquidation.
   It never sends a blind full-size order after a partial fill.
6. When the position is closed or the decision fails, `CompleteLiquidation` records the outcome
   (`filled`, `partially_filled`, `rejected`, `no_liquidity`, `stale`, `insurance_used`, `adl`).
   A failed/illiquid decision remains an auditable record rather than disappearing.

**Partial-first sizing and the waterfall.** The first target is the smallest lot that restores
health above maintenance plus a configurable buffer, capped by available depth, the per-cell
budget, the price band and the instrument's maximum order size. The target volume is a policy
input, not a fixed fraction of the position. Bankruptcy price is computed before the order. The
engine ADL/backstop auction pairs the liquidation IOC at the bankruptcy price; a surplus goes to the
grouped insurance pool, and an unfilled auction falls back to the pool, margin clawback and
socialized loss. Liquidation fees are posted to the same grouped pool, never to a per-instrument
silo. Partial-first is the default; a full liquidation is an escalation, not the first action.

**Concurrency, idempotency and failover.**

- One lease-elected worker owns a position/instrument shard. Do not run active-active writers for
  the same shard. The lease may be Kubernetes-based or a ledger-issued lease; the replicated
  `decision_id` plus `position_seq` is the final guard even if two workers briefly overlap.
- A lease expiry or leader change does not move a position. The new worker re-reads the risk index
  and current `position_seq`; the old worker's command is rejected if it is stale. The old decision
  record stays as evidence.
- A duplicate `StartLiquidation` is ignored by `decision_id`; a duplicate fill is deduped by
  `(target, log_index, ordinal)`. A retry must reuse the same decision id, not mint a new one.
- A crash after the decision append but before the engine write is recovered by the outbox
  dispatcher. A crash after the engine write but before the fill is recovered by the ingestor's
  cursor. A crash after a partial fill resumes from the new position sequence.
- If the mark goes stale during a retry, the worker halts new decisions and follows D6 rather than
  liquidating at the last trade or an arbitrarily old mark. If the engine is unreachable, the
  decision stays pending with bounded backoff; an operator can move the market to close-only.

**Backpressure, fairness and circuit breakers.**

- A mark crash can make thousands of positions liquidatable at once. The worker applies a per-cell
  decision budget, per-instrument fairness (round-robin between instruments rather than draining one
  book), and a bounded in-flight order count. The budget is a risk control, not just a performance
  knob.
- A mass-liquidation circuit breaker stops new risk-increasing orders, preserves cancels and
  reduce-only orders, and pages the on-call operator when queue age, insurance drawdown or
  liquidation failure rate crosses a threshold.
- The worker must not liquidate on a single-source mark, a stale mark, or a mark that diverges from
  the index beyond the D6 threshold. Price bands apply to orders, not to the mark; a clamp must not
  hide a real index move.
- An in-flight liquidation order reserves the position size so a concurrent reduce-only order does
  not over-close it; a fill rechecks the position sequence. A failed order releases its reservation
  through the normal terminal-order path.

**Observability and acceptance.** Emit per-instrument `liquidatable_positions`,
`liquidation_decisions_total{result}`, `liquidation_queue_age_seconds`,
`liquidation_time_to_first_fill_seconds`, `liquidation_partial_total`, `liquidation_full_total`,
`liquidation_failed_total{reason}`, `insurance_pool_balance`, `adl_total` and
`liquidation_budget_saturation`. Every decision record carries the mark, `mark_epoch`,
`position_seq`, target volume,
reason and evidence; raw mark ticks stay in market data, not the perp WAL. The acceptance drill
must cover a stale mark, a worker/leader kill mid-decision, duplicate decisions, a partial fill
followed by a crash, an engine leader change, no liquidity/price-band rejection, insurance
depletion/ADL, and a mass crash with 10k–100k liquidatable positions (the 100k auction/ADL drill is
in `cargo bench --bench positions` with a published SLO). The replay must reproduce the
same decision and clearing state hash without re-deriving the decision from a live mark.

**Non-goals.** The worker does not own positions, does not run per-mark ticks through Raft, does not
place untracked engine orders, and does not silently retry a stale decision under a new id. The
ledger orders decisions and fills; the mark service supplies observations.

### 6.5 Consistency, ordering and sharding

- The **perp ledger Raft log is the total order** for perp accounts, positions, funding and
  liquidation commands. Engine event ids `(target, log_index, ordinal)` are idempotency keys;
  cross-symbol order is the order those pages commit to the perp ledger, not wall-clock time.
- For isolated margin, positions are independent per instrument; no cross-symbol ordering is
  required for correctness beyond funding/mark commands.
- For cross margin (later), one account's equity spans instruments; a single perp cell must own all
  of that user's perp positions. The total order is then the perp ledger log; cross-cell fills need
  the existing two-posting/clearing-account pattern from `docs/LEDGER_SCALING.md`.
- Shard the perp ledger by **user range** when one cell saturates, not by symbol: a user's perp
  collateral and positions must stay together. A fill between users in different perp cells is two
  idempotent postings plus a per-cell clearing account; the router/completeness contract is
  §6.5.2 and D21.
- The **bridge is the only cross-ledger operation** (spot ⇄ perp). It is low-frequency, idempotent
  and reconciled; it is not on the fill path.
- Do not run active-active perp writers for the same user/asset.

### 6.5.1 User-range sharding (the scale-out axis)

**Decided 2026-12-05 (D11).** User-range sharding is the scale-out model; per-symbol sharding is
rejected for v1.

- **Day one:** one perp ledger cell (3 or 5 voters) for all users, and the existing spot ledger
  cell. Sharding is a scale-out step, not a launch requirement. One cell is also the v1 default at
  ~1M positions: it keeps fills atomic and avoids the router and ~90% cross-cell cost. Enable user
  cells only after a one-cell benchmark shows the apply, memory or snapshot budget is exceeded.
- **Scale-out:** add perp cells by contiguous **user-ID range**, using the same range map as the
  order-system shards and, once the spot ledger is partitioned, its cells. (The spot ledger is one
  cell today; the map is its target boundary.) A user's perp accounts, positions, open orders,
  margin and risk stay in one cell.
- **The engine stays per-symbol.** The perp ledger is not sharded by symbol: a user's collateral and
  positions span instruments, and a per-symbol split would block cross/portfolio margin and
  complicate liquidation. Per-symbol sharding is viable only for an isolated-only product and is
  rejected for v1.
- **Cross-symbol fills inside one cell are atomic** in the perp Raft log. A fill between users in
  **different** user cells cannot be one Raft entry; each cell applies its own idempotent posting
  against a per-cell clearing account (the `LEDGER_SCALING.md` pattern). This is the cost of
  sharding; one cell avoids it initially.
- **Mark and funding** are per-instrument updates delivered in batched commands (D20) that every
  perp cell applies to its users. A coordinator publishes the same replicated epoch/mark sequence
  to all cells; there is no global cross-cell transaction, and each cell's risk uses the same mark.
- **Routing:** the BFF/gateway and perp dispatcher route intents by `user_id` to the perp cell that
  owns that range. Treat a **subaccount** as the routing unit: one subaccount's collateral,
  positions, orders and margin stay in one cell (the dYdX/Hyperliquid model); a user with several
  subaccounts may have them in different ranges only because they are separate margin accounts.
  Engine event routing is separate: the ingest path maps `(target, engine_sequence)` to the owning
  cell, because the engine stream is per symbol and carries no user id (§6.5.2). The bridge uses
  the same range map, so a user's spot and perp accounts sit in the corresponding ordinal cells.
- **Failure/ownership:** each cell has its own leader, WAL, snapshots and release; a cell leader
  change does not move a user to another range. Rebalancing requires an explicit user-range
  migration, not an implicit reassignment.

### 6.5.2 Event routing and cross-cell fills

The engine event stream is per symbol and a `MatchEvent` carries order sequences, not a user or
cell id. With N user-range cells, having every cell consume every symbol stream fans out
`symbols × cells`; filtering inside each cell still reads the full global stream and wastes the
fetch budget.

- **One-cell v1:** a single **multi-target, coalescing perp ingestor** owns one cursor per engine
  target and applies pages to the one perp cell. No user routing is needed. It must handle
  thousands of targets without one process per symbol.
- **Sharded v2:** the perp dispatcher records `(target, engine_sequence) -> (order_id, cell)` when
  it binds an order; a **sequence→cell router** consumes each symbol stream once and forwards each
  event to the owning cell(s). A cross-cell fill becomes two idempotent postings against per-cell
  clearing accounts, plus a completion record keyed by `(target, log_index, ordinal)`.
- **Completeness contract:** both postings are eventually applied exactly once; the clearing
  account absorbs the interval; a missing posting alerts and moves the affected user/instrument to
  close-only until reconciled. At 10 cells roughly 90% of fills are cross-cell, so this protocol is
  launch-critical for sharding, not an edge case.
- **Page splitting and bind grace:** the router splits one engine page by owning cell and projects
  each fill into a per-cell posting with the local user's role (maker/taker), price, volume, fees
  and the counterparty clearing key. A sequence that is not bound yet is buffered within the
  existing bind grace; the page is not acknowledged to its cursor until every event is routed or
  the grace expires and the target is closed.
- **Alternative, not chosen for v1:** add a user/cell tag to the engine `Order`/`MatchEvent` so
  streams are self-routing. That is an engine wire/snapshot change and must be decided explicitly.

**D21** records the router vs engine-tag choice, the cross-cell clearing protocol and the one-cell
fallback. Implemented evidence: `tests/perp_router.rs` splits a cross-cell fill into two
idempotent postings and checks the duplicate/unbound gates; `tests/perp_router_ha.rs` kills a
three-voter taker cell's leader after the bind and proves the router follows the new leader for two
consecutive cross-cell fills.

### 6.5.3 Position ownership boundary (why positions are not a separate service)

The authoritative position state is **not** a standalone service. It lives in the same perp-ledger
state machine as perp collateral, margin holds, funding, insurance and the risk index. The rule:

> The service that owns a position must also own the collateral, margin, funding and insurance
> postings for that position. Positions and collateral are one consistency domain.

What is separate:

- the match engine (per symbol) — produces fills;
- the mark/index service — computes and publishes marks;
- the risk/liquidation worker — scans and **proposes** `StartLiquidation`;
- the dispatcher/ingestor — transports intents and events;
- the BFF/read model — queries and projects.

None of these owns authoritative position state. **The perp ledger is the position service.**

**Asset/mark changes are risk inputs, not out-of-band mutations.** The live mark stays off-ledger.
It becomes a replicated command only when a risk/trigger decision uses it: `StartLiquidation`,
`TriggerPerpConditional` and `AdlDecision` carry the mark, position/order sequence and evidence.
Normal fills and placements do not carry marks. Fills and
liquidation commands are ordered in the same Raft log; mark ticks are not in the log, so there is
no mark-tick ordering claim. The risk worker may be event-driven and low-latency, but its proposal
becomes authoritative only when the ledger appends it.

Why not a separate position service:

- a fill changes position, collateral, fees, realized PnL, funding and possibly insurance in one
  transition; splitting them creates a distributed transaction or saga on the hot path;
- a fill and a decision command can arrive in different orders; the ledger orders them and rejects
  a stale decision via `position_seq`/`order_seq`, which a separate position service could not do
  without cross-service sequencing;
- the liquidation waterfall (bankruptcy price → insurance pool → ADL) must be atomic with the
  position update; a separate insurance service reintroduces the cross-group handoff D1 rejected;
- a read-only position projection is fine and useful; an authoritative position store outside the
  ledger is a second writer and will diverge.

**If a separate position service is still desired:** make it a read model (indexer/projection) or a
stateless risk scanner. If it owns positions and mutates them, it must also own collateral, margin,
funding and insurance — i.e. it is the perp ledger, not a separate service.

This matches the industry split: matching vs clearing/risk, not positions vs collateral/risk.
Hyperliquid's order books reference the clearinghouse; dYdX's subaccounts module owns
positions/collateral; Binance/OKX/Bybit run a risk/liquidation engine around the matcher.

### 6.6 Collateral bridge

The bridge moves USDT between the spot ledger and the perp ledger:

1. **Spot → perp:** the spot ledger debits the user's available USDT and credits a perp-escrow
   account in the same spot Raft entry, recording a unique `transfer_id`. A bridge worker then
   submits `CreditPerpCollateral { transfer_id, user, amount }` to the perp ledger. The perp ledger
   is idempotent by `transfer_id`. The worker retries on failure; the user sees the transfer pending
   until the perp credit is applied.
2. **Perp → spot:** the perp ledger debits the user's perp available balance and records a
   `DebitPerpCollateral { transfer_id }`; the bridge worker submits the matching spot transfer from
   escrow to the user. The spot ledger is idempotent by `transfer_id`.
3. **Reconciliation:** a periodic job checks `sum(perp collateral liabilities) == spot escrow
   balance` and that every transfer is either fully applied or pending with a retry; gaps alert and
   stop perp risk-increasing entry if the backing is not exact.

The bridge can be a small stateless worker plus a durable transfer table in one of the ledgers.
The exact shape (a bridge Raft group vs a worker with a transfer table) is **D18**. The bridge is
the main new operational risk of the separate-ledger design; it must be built and drilled before
the perp market launches.

**Implemented shape (2026-12-06, snapshot/wire v6).** The durable `BridgeTransfer` table lives in
the perp ledger and records direction, staged progress, failure reason and timestamps. `perp-bridge`
deposits/withdraws in idempotent steps: deposit is spot user `Withdraw` -> spot escrow `Deposit` ->
perp `CreditCollateral`; withdrawal is perp `DebitCollateral` -> spot escrow `Withdraw` -> spot user
`Deposit`. The spot ledger keeps its existing wire/snapshot because the escrow is a reserved spot
user id and bridge external refs are namespaced under `BRIDGE_REF_NAMESPACE` (the high bit), so a
retry of either spot command is either applied or `duplicate_external_ref`, both treated as success.
A crash between any two commands resumes from the replicated stage without moving funds twice.
Reconciliation compares the spot escrow balance with perp user collateral, stores the observation
in `SetBridgeBacking`, and gates new non-reduce-only perp placements/amends/conditional triggers
with `bridge_not_backed` while `spot_escrow < liability`; cancels and reductions stay available.
Pending/failed transfers and a stuck-age report are exposed through the read surface and worker
logs. The live mark/liquidation slices remain.

---

## 7. Perp ledger design

### 7.1 State

The perp ledger starts from the ledger crate's account/hold/outbox patterns, but has its own
`PerpTypeConfig`, state machine, wire and snapshot:

```rust
struct PerpState {
    accounts: FxHashMap<AccountKey, Buckets>,        // perp available/held
    holds: FxHashMap<HoldId, Hold>,
    instruments: FxHashMap<InstrumentId, InstrumentSpec>,
    targets: FxHashMap<TargetId, TargetInstrument>,  // engine target -> instrument
    positions: FxHashMap<UserId, FxHashMap<InstrumentId, Position>>, // keyed per-user reads
    instrument_positions: FxHashMap<InstrumentId, BTreeSet<UserId>>, // funding sweeps, ordered
    position_counts: FxHashMap<InstrumentId, u64>,   // incremental, no scans for aggregates
    orders: FxHashMap<OrderId, PerpOrderIntent>,
    user_orders: FxHashMap<UserId, SmallVec<OrderId>>, // open orders only
    conditional_orders: FxHashMap<OrderId, ConditionalOrder>, // mark/last-price triggers
    instrument_conditionals: FxHashMap<InstrumentId, BTreeSet<TriggerKey>>, // ordered trigger scan
    decisions: FxHashMap<DecisionId, DecisionRecord>,         // bounded audit/query retention
    client_keys: FxHashMap<(UserId, ClientKey), OrderId>, // bounded retry dedupe
    sequence_orders: FxHashMap<(InstrumentId, u64), OrderId>,
    outbox: FxHashMap<(OrderId, OutboxKind), OutboxRecord>,
    pending_outbox: BTreeMap<(TargetId, u64), OutboxKey>, // per-target claimable page
    risk_index: FxHashMap<InstrumentId, BTreeMap<RiskKey, RiskEntry>>, // per-instrument liq index
    funding_sweeps: FxHashMap<(InstrumentId, u64), FundingSweep>,      // resumable chunked settle
    open_interest: FxHashMap<InstrumentId, Fixed>,
    funding: FxHashMap<InstrumentId, FundingState>,
    insurance_pools: FxHashMap<InsurancePoolId, InsuranceFund>,
    clearing: FxHashMap<InstrumentId, AccountKey>,
    mark_checkpoint: FxHashMap<InstrumentId, MarkPoint>, // optional read/backstop, not fill input
    mark_checkpoint_epoch: u64,
    last_funding: FxHashMap<InstrumentId, u64>,
    engine_cursor: FxHashMap<TargetId, EventId>,
}
```

The spot ledger's accounts and positions are untouched. The perp ledger has its own dedupe map,
outbox leases, snapshots and wire version. The outbox has a per-target claimable index so a
1,000-target dispatcher never scans all records. Positions are nested by user then instrument for
per-user reads, with a per-instrument ordered user set for funding/mark sweeps (a user-nested map
alone would make a single-instrument funding sweep scan all 1M positions). Open
orders carry a per-user index, so `GetPositions(user)`/`GetOpenOrders(user)` do not scan the 1M
position/order sets; terminal entries are removed from both. The risk index is **per instrument**,
never one global price-keyed map: a risk scan for instrument X must not scan positions in the other
999+ instruments. The ledger updates the index on position changes; the risk worker queries a
bounded page for the current mark. Each instrument's map is queried by the liquidatable side
(`mark <= liq` for longs, `mark >= liq` for shorts) with lazy deletion, so a scan costs
`O(liquidatable + log n_instrument)`.

Capacity is a first-class constraint: a 1M-position cell needs a published positions/accounts/bytes
and snapshot budget, terminal-order/position retention (including a bounded `client_keys` dedupe
map, bounded `decisions`/conditional records, and removal of terminal orders from
`user_orders`/`sequence_orders`), and either a snapshot cap above the current
256 MiB gRPC limit or user cells of ~100k positions. See §7.4 and
`docs/perp/PERPETUAL_SCALE_AUDIT.md` §4–§5.

### 7.2 Commands and APIs

New perp wire commands:

- `ConfigureInstrument { spec }`
- `ConfigureTarget { target, engine_id, instrument }`
- `PlacePerpIntent { order_id, client_key, user, instrument, side, price, volume, leverage,
  reduce_only, hold_id, hold_amount, engine_order }`
  (no mark: initial margin uses the order price/leverage; the gateway/risk service checks the
  live-mark price band; v1 is one-way with no `margin_mode`/`position_side` field)
- `PlacePerpConditional { order_id, client_key, user, instrument, side, price, volume, leverage,
  reduce_only, trigger_kind, trigger_price, trigger_source, engine_order }` /
  `CancelPerpConditional`
  (`trigger_source = Mark` is stored and fired by the perp trigger service; `Last` maps to the
  engine's stop order and stays in the engine log)
- `CancelPerpIntent` / `AmendPerpIntent { order_id, new_price, new_volume, new_hold_amount }` /
  `ConfirmAmend` / `RejectAmend`
- `BindPerpOrder { order_id, engine_id, engine_sequence, cell }` / `RejectPerpOrder` /
  `CancelPerpOrder` / `ExpirePerpOrder`
- `ApplyPerpEvents { pages: Vec<PerpEventPage> }`, where
  `PerpEventPage { target, engine_id, events }`. The multi-target writer coalesces pages from many
  targets into one Raft entry (bounded by events/bytes); each page keeps its own
  `(target, log_index, ordinal)` idempotency. **No mark field**: fills are applied from fill
  price/volume/fees.
- `ApplyPerpPostings { target, engine_id, cursor, postings }` — one cell's side of a routed page
  (cross-cell fills), page-aligned cursor and `(target, log_index, ordinal)` idempotency.
- `SetTargetStatus { target, close_only, reason }` — replicated close-only gate for a target.
- `SetMarkCheckpoint { epoch, marks: Vec<(instrument, index, mark, timestamp_ms)> }`
  (optional read/backstop checkpoint, default 60 s; not a feed and not required for fill apply)
- `AddPositionMargin` / `RemovePositionMargin`
- `BeginFundingSweep { instrument, funding_epoch, funding_index, timestamp_ms }` /
  `SettleFundingChunk { instrument, funding_epoch, chunk_id, funding_index, postings }` /
  `EndFundingSweep { instrument, funding_epoch }` (bounded, resumable; never one 1M-position entry)
- `StartLiquidation { decision_id, position, position_seq, target_volume, mark_epoch, mark,
  bankruptcy_price, evidence }` / `ApplyLiquidationFill { decision_id, fill }` /
  `CompleteLiquidation { decision_id, outcome }`
  (target_volume is the partial/full size chosen by the risk worker; `position_seq` must match the
  current position, otherwise the command is rejected as stale and the worker re-reads and retries)
- `TriggerPerpConditional { decision_id, order_id, trigger_kind, position_seq, mark_epoch, mark,
  reason, evidence }` (mark-price take-profit/stop-loss; the ledger logs the trigger decision,
  then the outbox places or cancels the order; `trigger_kind` is `TakeProfit` or `StopLoss`)
- `StartLiquidationAuction { decision_id, user, instrument, position_seq, volume, mark_epoch, mark, reason, evidence }` (implemented; pairs the liquidation IOC with engine ADL and the insurance backstop)
- `AdlDecision`/`AdlFill` and insurance-fund transfer governance (later)
- `SetRiskLimits { instrument, margin_tiers, max_position, max_order, price_band_bps,
  funding_notional }` (a subset of `InstrumentSpec`; validated pre-Raft)
- `CreditPerpCollateral { transfer_id, user, amount }` /
  `DebitPerpCollateral { transfer_id, user, amount }`

Read APIs: `GetInstrument`, `GetPosition(user, instrument)`, `GetPositions(user)`,
`GetOpenOrders(user)`, `GetAccountRisk(user, mark)` (the caller supplies the live mark; read-only,
not a state transition) or raw positions for the risk service, `GetAdlRank(user, instrument)`,
`GetFunding(instrument)`,
`GetLiquidationPrice`, `GetMarkCheckpoint(instrument)` (last checkpoint, not a live feed),
`GetInsurancePool(pool)`, `GetRiskOrders(instrument, limit)`, `GetBackstop(asset)`, `GetLiquidatable(instrument, mark, cursor, limit)` (bounded page for the
risk worker), `GetTriggerable(instrument, mark, cursor, limit)` (bounded page of conditional orders
whose trigger is crossed), `GetDecision(decision_id)`, `GetConditionalOrder(order_id)`,
`GetTargetStatus(target)`, `GetBindings(after, limit)`, `GetPosting(target, log_index, ordinal)`,
`GetTransfer(transfer_id)`.

Only commands that make a **mark-based state transition** carry a mark. In v1 those are
`StartLiquidation`, `StartLiquidationAuction`, `TriggerPerpConditional` (with `position_seq`/`order_seq`,
`mark_epoch` and `mark`); funding carries its price-weighted index. `PlacePerpIntent` and
`ApplyPerpEvents` carry **no mark**. `apply` never reads an untracked
live mark, so every voter applies the same sequence. `SetMarkCheckpoint` is an optional coarse
read/backstop checkpoint, not the live feed; it can be disabled if every read path supplies a live
mark. The oracle service may be leader-elected, but its output only becomes authoritative when the
ledger accepts a decision command or a checkpoint.

### 7.3 Apply rules and invariants

- A perp order cannot be placed without a valid instrument and enough available perp collateral;
  initial margin and fee holds are created atomically from the order price/leverage. The
  gateway/risk service enforces the live-mark price band (and a market order's slippage bound)
  before submission; the ledger's checkpoint is a backstop, not a per-order input. A resting order
  that falls outside the band after a mark move is cancelled (or made reduce-only) by the
  risk-worker sweep, so a stale order cannot print far from the mark.
- A fill's `(target, engine_id, log_index, ordinal)` is idempotent. Duplicate pages are ignored;
  an unknown sequence is retried within the bind grace, then closes the target (existing ingestor
  behavior). The fill is applied from fill price/volume/fees; it does **not** read or carry a mark.
  The risk worker observes the applied fill and the live mark, computes the post-fill health and
  submits `StartLiquidation` with the current `position_seq` and mark if maintenance is breached.
  The ledger rejects a stale `position_seq`, so a liquidation never applies to a position that
  changed after the risk decision. A fill is not retroactively rejected; it is liquidated through
  the normal command path.
- A risk/trigger decision is idempotent by `decision_id`; a stale `position_seq`/`order_seq` is
  rejected and the risk/trigger service re-reads. `apply` never re-evaluates the decision against a
  live mark. `TriggerPerpConditional` stores the trigger decision and then places/cancels through
  the outbox; a mark-price TP/SL is not sent as an untracked engine order. The engine's own stop
  orders remain last-trade-triggered and log their own deterministic trigger events. The outbox
  record carries `decision_id`; the engine fill maps back through `sequence_orders`, so a
  liquidation/TP-SL fill is linked to its decision for clearing and replay.
- One-way position: buy reduces a short then opens/increases a long; sell is the mirror. Realized
  PnL is booked on the reduced quantity; the remaining position keeps its entry price.
- A position cannot cross through zero in one fill under reduce-only; the risk-layer reservation
  must reject/cancel the excess. An increase order is allowed to flip only if it is not reduce-only
  and passes the projected margin/limit checks.
- Margin = isolated position margin; the perp account's available/held buckets are separate from
  spot. Cross margin later uses account equity.
- Realized PnL and funding post against the per-instrument clearing/funding accounts; every perp
  asset's postings sum to zero.
- The insurance **pool** is a perp ledger account in the settlement asset; every liquidation fee,
  surplus and shortfall is a balanced posting, never an off-ledger adjustment. Liquidations book at
  the bankruptcy price; the pool absorbs the difference. ADL (ranked by leveraged PnL) or the
  defined socialized-loss fallback is used only when the pool cannot absorb the loss.
- Snapshot canonicalization must include accounts, positions, orders, conditional orders, bounded
  decision records, funding indexes, mark checkpoints, clearing/funding/insurance accounts and the
  engine cursor; the state hash must be deterministic.
- The spot ledger's escrow balance must equal the sum of perp collateral liabilities; the bridge
  reconciliation enforces it.

### 7.4 Performance design

The perp ledger is in-memory and deterministic:

- O(1) `FxHashMap` position updates keyed by `(user, instrument)`; no database, no lock beyond the
  state-machine writer, no allocation on the fill path beyond the command/page buffers.
- Batch fills into pages and coalesce pages **across targets** into one perp Raft entry per flush;
  reuse group commit/WAL amortization. Bound `ApplyPerpEvents` by both event count and bytes; the
  64 MiB gRPC message cap is a transport limit, not a page budget. One entry per target at 1,000
  targets would otherwise drive 1,000 entries/s and a snapshot every ~100 s at the ledger's
  100k-entry policy.
- Use a **cumulative funding index** so accrual is O(1) per touched position, not a scan per fill.
  Cash settlement is chunked and resumable (`BeginFundingSweep`/`SettleFundingChunk`/
  `EndFundingSweep`, idempotent by `(instrument, funding_epoch, chunk_id)`); never one entry that
  iterates 1M positions. Bound each chunk by postings/bytes (e.g. 1,000–10,000 postings) and keep
  the sweep cursor deterministic so a leader change resumes at the same chunk.
- Isolated liquidation scans are **bounded pages** from the per-instrument index
  (`GetLiquidatable`); the risk worker never clones the index or scans all symbols on one RPC.
- Conditional TP/SL triggers use a **per-instrument ordered index** (`GetTriggerable`); the trigger
  service pages only the crossed range, not every conditional order.
- Isolated liquidation: a **per-instrument** `BTreeMap` keyed by `(liquidation_price, user)` inside
  `FxHashMap<InstrumentId, _>`. A mark update scans only that instrument and only the side that can
  be crossed (`mark <= liq` for longs, `mark >= liq` for shorts), with lazy updates on fill/margin
  changes. A single global price-keyed map would force a 1M-position scan per mark. Cross margin
  would need an account-level risk index; that is deferred.
- **Liquidation throughput is bounded:** a budget of positions/commands per second per cell,
  prioritized/batched engine orders through the existing `Batch` path, a bounded outbox queue, and
  a defined insurance/ADL fallback when the budget is exceeded. A mark crash can make tens of
  thousands of positions liquidatable at once; this needs a measured drill, not just a scan.
- Avoid full-state clones on batch apply (the spot ledger issue #41a). A perp ledger can use a
  copy-on-write overlay or incremental snapshot/rollback from the start.
- **Snapshot/memory budget:** a 1M-position cell is ~1–3 GB per voter when positions, map
  overhead, risk index, accounts, orders/outbox and encode buffers are counted, not the earlier
  ~100–200 MB estimate. The current gRPC snapshot cap is 256 MiB; the perp service needs its own
  configurable cap, incremental/COW snapshots and terminal retention, or user cells of ~100k
  positions (~50–100 MB snapshots). Snapshot encode/write stays outside the apply lock. Use a
  **time/byte-based snapshot policy** (e.g. 30–60 min or a WAL byte cap), not only a log-entry
  count: at 1,000 targets the entry rate can be high even when each entry is small. Provision WAL
  capacity for the snapshot interval (e.g. 18–36 GB at 10 MB/s for 30–60 min) and alert on WAL
  bytes, not just entries.
- **Multi-symbol ingestion:** one cursor per engine target, bounded concurrency and coalescing; a
  perp cell with 1,000 symbols cannot use one process per symbol. Oracle computation shards by
  symbol group and publishes the same epoch to every cell.
- Reads are **keyed and paged** (`GetPosition`, `GetPositions(user)`, `GetOpenOrders(user)`, bounded risk pages), and
  dashboards use incremental per-instrument/cell aggregates. Never clone the full 1M-position
  cell for a per-user poll or an all-user snapshot; the spot BFF's all-user cache pattern does not
  scale to perp positions. Each perp cell enforces a **per-cell read budget**: every read RPC
  acquires a permit charged by its bounded page (`1 + ceil(limit / 64)` units; point reads cost
  1) against concurrent-request (default 256), weighted in-flight-unit (default 4,096) and
  one-second rate (default 100,000 units) limits, rejecting excess reads with
  `RESOURCE_EXHAUSTED` and a retry hint. `bindings_page` seeks the retained log instead of
  filtering it, triggerable pages fall back to a lazy bounded scan on a mass mark move, bridge
  complete/failed/all pages merge creation-ordered derived indexes, and console position/order
  pages read derived indexes. The limits are `--max-inflight-reads`,
  `--max-inflight-read-units`/`--read-units-per-sec`; `PerpLedgerService.spec.readBudget` renders
  them, and the BFF maps exhaustion to HTTP `429 perp_read_budget`.
- Co-locate the perp cell with the engine/oracle fleet (same region/AZ) for low fill/mark latency;
  one cell serves many engine targets, so this is a network-placement rule, not one process per
  symbol.
- Measure against the audit scenario: fills/s, p50/p99 apply, per-instrument mark scan, chunked
  funding, snapshot build/install/restart, memory at 1M positions, multi-target ingestor
  throughput, mass-liquidation queue age and insurance shortfall. Targets are 100k fills/s per
  cell, p99 amortized apply < 10 µs per fill (entry-level p99 at the chosen page size) and 1M open
  positions; they remain hypotheses until measured. See
  `docs/perp/PERPETUAL_SCALE_AUDIT.md`.

### 7.5 Durability, recovery and release independence

- The perp ledger has its own WAL, snapshots, wire and Raft group; the spot ledger is untouched.
- A perp intent/fill/funding/decision command is a normal perp Raft entry; the response
  waits for the entry to be applied.
- Snapshot version starts at v1 for the new service (not a migration of the spot ledger's v6);
  wire version starts at v1. The perp ledger can evolve independently; there is no mixed-version
  support within its own voters.
- Restart = open perp snapshot + replay the perp log; the perp ingestor resumes from the replicated
  cursor. A crash between the engine fill and the perp apply replays the same idempotent
  `(target, log_index, ordinal)` page.
- The spot ledger's escrow/backing is reconciled with perp liabilities; a perp restart does not
  require a spot ledger restart.
- The PostgreSQL/audit projection must cover perp accounts, positions, funding and insurance; it is
  async and off the hot path.

---

## 8. Integration with the current systems

### 8.1 Match engine

- Linear v1 needs **no matcher change**: price-time matching, market/IOC/FOK/post-only/stop and
  quote fees already cover the order semantics. The engine's `SymbolConfig` remains the
  precision/fee source; the perp `InstrumentSpec` lives in the perp ledger/control plane and maps a
  target to an instrument. The renderer must validate that the two configs agree on symbol, assets,
  ticks and fee policy.
- The engine order carries no leverage/position side. The perp risk layer enforces those before the
  engine write; reduce-only is a reservation (D10).
- Fill events already carry price, base volume, notional, maker/taker fees and sides; enough to
  update a linear perp position.
- If v2 adds a contract multiplier or inverse contracts, the engine fire-size/notional and fee
  formulas need an instrument-aware extension. Do not infer margin from `quote_asset`.

### 8.2 Spot ledger and bridge

- The spot ledger keeps its current accounts/holds/orders; the perp escrow is a **reserved spot
  user id** and the bridge uses the existing `Deposit`/`Withdraw` primitives with namespaced
  external refs. No spot wire/snapshot change is needed.
- The bridge maps `transfer_id` to a spot transfer and a perp credit/debit in a replicated
  `BridgeTransfer` table; every leg is idempotent. A periodic reconciliation checks escrow vs perp
  liabilities and gates new risk when under-backed.
- No perp fill is applied to the spot ledger; the spot ledger sees only collateral transfers.

### 8.3 BFF, dispatcher and ingestor

- BFF: spot and perp ledger clients; perp ticket fields (leverage, margin mode, position side,
  reduce-only); a `PlacePerpIntent` route returning `202`; positions/PnL/funding/liquidation/risk
  views keyed by user and paged (no all-user position clone); a spot↔perp transfer route; no
  authoritative leverage in process memory. The order path is a direct gRPC write, not the 1 Hz
  desk poll; co-locate the order gateway with the perp cell for latency (dYdX OEGS/Hyperliquid
  co-location analogue).
- Perp dispatcher: same single-writer discipline as the spot dispatcher, but **multi-target**:
  per-target lanes/queues with bounded concurrency and coalescing, so 1,000 engine targets do not
  mean 1,000 processes. Perp intents and liquidation intents share the perp outbox with
  deterministic keys.
- Perp ingestor: a **multi-target, coalescing** worker with one cursor per engine target, bounded
  concurrency and paged applies (1,000 symbols must not mean 1,000 Deployments). It coalesces
  pages from many targets into one `ApplyPerpEvents` entry per flush, so the perp ledger's entry
  rate does not scale with the symbol count. It applies fills to the perp ledger; the existing
  unknown-sequence grace covers the engine-write/perp-bind race.
  Position/margin updates are in the same page apply as fees/PnL. When user cells are introduced,
  a sequence→cell router owns the stream fan-out (§6.5.2, D21) instead of every cell reading every
  symbol.
- The spot dispatcher/ingestor remain unchanged.

### 8.4 Oracle and market data

- A dedicated **index/mark-price service** aggregates external index sources, computes the mark and
  funding premium, publishes the live mark to the risk worker/market data, and optionally writes a
  coarse `SetMarkCheckpoint` (D20). It needs health, source quorum, stale/deviation guards and a
  leader/lease for publication; shard its symbol loops when there are thousands of instruments.
  High-frequency ticks go to public market data, not the perp ledger WAL; a risk/trigger decision
  carries the mark it used.
- Public market data: mark price, index price, funding rate, predicted funding, next funding time,
  open interest, liquidation summary, insurance-pool balance and ADL risk/warnings.
- Private/authenticated: positions, perp margin, PnL, liquidation price, funding accrual, risk state
  and transfer status.
- The market-data system can carry public mark/funding streams; private position data belongs on the
  perp/BFF API.

### 8.5 Control plane

- Add a **PerpLedgerService**/perp market CRD with instrument/margin/funding/oracle parameters; render
  the perp StatefulSet, Services, PDB, NetworkPolicy, oracle/bridge workers and perp
  dispatcher/ingestor.
- New images/versions for the perp ledger, oracle and bridge; the spot ledger image stays
  unchanged. Release gates block wire/snapshot-incompatible perp mixes.
- Risk controls in the manager: leverage caps, OI caps, price bands, oracle source health,
  liquidation alerts, grouped insurance-pool balance/drawdown, ADL warnings, funding schedule,
  bridge reconciliation and a kill switch that moves the perp market to close-only.

---

## 9. Work breakdown

| Workstream | Deliverables | Done when |
|---|---|---|
| **0. Decisions and contract spec** | D1, D2, D11, D18 and D21 are decided; sign off §10 D3–D10, D12–D17 and D19–D20; publish the v1 contract spec (linear, isolated, USDT, leverage tiers, funding, liquidation, oracle, bridge, user-range sharding, mark transport, event routing) and the capacity budget from the scale audit. | The spec is versioned and the implementation workstreams can start without reopening P0 decisions. |
| **1. Perp ledger foundation** | New `matchengine-perp-ledger` crate/service: Raft type config, WAL/snapshot (independent, currently v6), accounts/holds, outbox, gRPC API, state hash, per-cell capacity metrics. **Foundation landed in [`perp_ledger/`](../../perp_ledger/README.md)**: instruments, USDT collateral, idempotent bridge credit/debit, perp intents/outbox, ordered engine-event apply, mark checkpoints, snapshots, gRPC/read and e2e tests. | A perp ledger boots, snapshots, restarts and survives a leader kill without touching the spot ledger; the snapshot cap and memory budget are configurable. |
| **2. Instrument and target registry** | `InstrumentSpec`, `ConfigureInstrument`, `ConfigureTarget`, control-plane CRD/settings, BFF reads. | A perp target resolves to one instrument/spec; a bad/unknown target is rejected before Raft. |
| **3. Collateral bridge** | Spot escrow account/transfer, perp credit/debit commands, idempotent `transfer_id`, worker, reconciliation report and alerts. **Landed (#46b, snapshot/wire v6)**: reserved spot escrow user, existing-call spot legs, replicated `BridgeTransfer` table, `perp-bridge` worker/CLI, crash-resumable stages, `bridge_not_backed` gate and stuck/failed reporting. | Spot→perp→spot round trips are exactly-once across restart; escrow equals perp liabilities; a stuck transfer alerts and blocks new risk. |
| **4. Mark/index service** | Oracle sources, robust aggregation, three-reference median + deviation guard, 1–3 s live cadence, stale/deviation guards, sharded symbol loops; risk/trigger decisions carry the mark; optional coarse `SetMarkCheckpoint`. | The live mark is deterministic per epoch and blocks new risk on stale/divergence; normal placements/fills write zero mark bytes; only decisions + the optional checkpoint touch the WAL. |
| **5. Position/margin core** | Positions, perp margin holds, PnL, cumulative funding index, **per-instrument** liquidation index, chunked funding sweeps, clearing/funding/insurance accounts, incremental aggregates, model tests. **Landed (#46d at snapshot/wire v2; now v6)**: hold→position margin, entry/realized/unrealized PnL, partial close/flip, liquidation price, separate long/short price index, nearest-first liquidation candidates, OI/counts, grouped insurance registration and funding sweeps. | Deterministic replay reproduces the state hash; 1M-position memory/snapshot/restart passes within the published per-cell budget. **Measured**: 1M positions, 301 ms derived-index restore, 0.75 µs fill-apply p50 / 1.13 µs p99, 5.18 ms per 10k-position funding chunk, 128 B/position. |
| **6. Perp order path** | `PlacePerpIntent`/cancel/amend, pre-trade margin, perp outbox/dispatcher, bind/reject, 202/status, mark-based `PlacePerpConditional`/`TriggerPerpConditional`. **Landed**: place/cancel/amend, replicated outbox leases (`ClaimOutbox`, snapshot v3), per-target engine-batch coalescing, one ledger batch per page, rejected-cancel handling, ingestor-confirmed amend and the conditional decision log with target close-only (snapshot/wire v5). The live mark-trigger worker lands with #46c. | Place→rest/cancel and reject paths are idempotent across restart; perp margin is reserved/released exactly once; a triggered conditional is a logged decision, never an untracked engine order. |
| **7. Fill ingestion and position lifecycle** | Multi-target coalescing perp ingestor and dispatcher lanes, `ApplyPerpEvents` without marks, `TriggerPerpConditional` decision log, open/increase/reduce/close, fees, realized PnL, reduce-only reservation; D21 router/cross-cell protocol for the sharded step. **Landed**: `PerpIngestorSet`, repeated `--ingest` mappings, two-target/two-engine e2e, 1,000-target claim/bind/cursor evidence, same-cell `ApplyPerpEvents`, cross-cell `ApplyPerpPostings`, binding log and `--cell` router. | Partial fills, flips, reduce-only races and duplicate pages settle correctly; 1,000 targets ingest without one process per symbol; cross-cell postings reconcile when sharding is enabled. |
| **8. Funding** | Funding schedule, premium index, cumulative index, bounded/resumable `BeginFundingSweep`/`SettleFundingChunk`/`EndFundingSweep`, API/UI. The sweep engine, funding-index accrual (#46d) and the `perp-funding` schedule/venue-rate producer (#46f) are landed; a 1M-position sweep drill and dynamic premium/interest curves remain. | Longs/shorts pay correctly at the boundary; a 1M-position sweep completes in bounded chunks and resumes after a leader kill; funding is idempotent and zero-sum. |
| **9. Liquidation and insurance** | Per-instrument risk index (landed in #46d), lease-guarded decision producer, prioritized/batched liquidation orders under a per-cell budget, **incremental partial-first** liquidation, `decision_id`/`position_seq` staleness and replay, bankruptcy-price accounting, grouped `InsurancePoolId` funds with new-listing seeding, ADL ranked by leveraged PnL, socialized-loss/backstop fallback. **See §6.4.3 for the worker lifecycle, freshness contract, idempotency and failover.** | A mass-mark-crash drill (10k–100k liquidatable positions) stays within the liquidation budget; queue age is bounded; the grouped insurance pool balances; a depletion drill has a defined outcome. |
| **10. BFF/API/UI and market data** | Perp ticket, positions, margin, PnL, liquidation price, funding, risk, ADL rank, insurance-pool balance, TP/SL with explicit mark-vs-last trigger source, spot↔perp transfer; keyed/paged reads and incremental aggregates; mark/funding/liquidation/ADL streams; low-latency gateway path. | A user can transfer collateral, trade, monitor and close a perp position; private data is isolated; no read path clones the full position cell; public risk feeds match the industry contract. |
| **11. Control plane and ops** | PerpLedgerService CRD/renderer/operator, oracle/bridge workloads, shard map/event router, images, rollout, metrics/alerts/runbooks, kill switch. | The lab cell deploys, rolls and recovers a perp market independently of the spot ledger; the supported symbol/cell ceiling is tested or documented. |
| **12. Performance, chaos and compliance** | The scale-audit matrix plus the industry benchmark: 1M positions in one cell and in 10 user cells, 1,000–5,000 symbols, 100k fills/s, mark A/B (1 s batch vs off-ledger + decision-only mark + optional 60 s checkpoint), 1–3 s live mark, 1/2/4/8 h funding, incremental liquidation, grouped insurance/ADL, leader kills, bridge/oracle failure, retention; KYC/jurisdiction decisions. | Measured targets and WAL/memory/snapshot numbers are recorded; failover preserves positions/collateral; the one-cell decision (or the user-cell shard trigger) is evidence-based; the regulatory checklist is signed off. |

Suggested milestones:

- **M0 (design gate):** §10 decisions signed; no code beyond prototypes.
- **M1 (perp ledger shadow):** perp ledger + bridge + mark/position state built from simulated
  fills; verify math, snapshots, bridge reconciliation and dashboards without accepting perp
  orders.
- **M2 (isolated trading):** perp order path, fills, PnL, mark price; liquidation in alert-only
  mode; the 1M-position single-cell benchmark (memory, snapshot, restart) has passed or the shard
  trigger is accepted.
- **M3 (production candidate):** funding, liquidation orders, insurance fund, ADL/fallback, bridge
  failure and oracle failure drills, load and chaos evidence.
- **M4 (scale):** cross margin, hedge mode, inverse/multi-collateral, unified-margin decision as
  needed.

---

## 10. Open decisions

These are the decisions to settle before implementation. Recommendations are starting points, not
silent choices.

| ID | Decision | Options | Recommendation | Blocks |
|---|---|---|---|---|
| **D1** | Position/collateral authority | Unified ledger; separate perp ledger + bridge; position-only over spot collateral | **DECIDED 2026-12-05: separate perp ledger owning perp collateral + bridge**; unified only if D19 requires a unified margin account | Fill atomicity, release model, state/service layout |
| **D2** | Margin mode | Isolated; cross/portfolio | **DECIDED 2026-12-06: isolated margin v1**; cross and portfolio margin are a later phase tracked with D19 (portfolio margin), not v1 | Risk math, liquidation, sharding |
| **D3** | Position mode | One-way net; hedge (long/short) | **One-way v1**; hedge later | Order semantics, position state |
| **D4** | Collateral/asset | USDT only; USDC/multi; bridge/escrow model | **DECIDED 2026-12-06 (MVP): USDT-only collateral, perp-ledger accounts, reserved spot escrow user and the idempotent `perp-bridge`**. Fundamental scenarios: user deposit, perp trade, partial close, withdrawal, and under-backed bridge gate. Deferred: USDC/multi-asset collateral, cross-collateral, chain/bank deposit rails and multi-escrow. | Bridge, accounts, margin |
| **D5** | Contract shape | Linear base-quantity; linear contracts; inverse | **Linear base-quantity v1**; multiplier/inverse later | Engine notional, margin, fees |
| **D6** | Index/mark price | Source set, aggregation, mark formula, stale/deviation fallback | **DECIDED 2026-12-06 (MVP): copy the Binance USD-M `indexPrice` as the mark for the instrument, with a freshness/health guard.** Halt new risk and liquidation decisions on a stale/unavailable mark; price bands apply to orders, not to the mark; mark-based TP/SL stays a logged `TriggerPerpConditional`. The three-reference median (basis EMA, funding-time basis, contract reference) remains implemented as the production path and is the source for independent-oracle evidence. Deferred: licensed/multi-site index sources, source-failover drills and a median-vs-Binance comparison at scale. | Margin, PnL, liquidation, funding |
| **D7** | Funding | Interval, premium formula, cap/interest, settlement timing | **8h default, 1/2/4h optional with `8/N` normalization; premium clamped; cumulative index + periodic cash settlement; mark-price notional default, index available and explicit, never mixed** | PnL, funding account, UI |
| **D8** | Liquidation and shortfall | Mark vs last; partial vs full; insurance fund; ADL/clawback | **DECIDED 2026-12-06 (MVP): mark-price liquidation, incremental partial-first then full, bankruptcy-price settlement, fee/surplus/shortfall through a grouped insurance pool, engine-order ADL plus an insurance-vault backstop auction at the bankruptcy price (2026-12-07), a margin-clawback fallback for unfilled auctions, and a pro-rata socialized-loss fallback across open margins.** Fundamental scenarios: single partial then full close, worse-than-bankruptcy fill absorbed by the pool, insurance depletion followed by ADL/backstop, and a balanced post-liquidation book. Deferred: cross-margin/portfolio shortfall, dynamic curves and insurance governance. | Risk engine, launch approval |
| **D9** | Leverage/risk limits | Max leverage, margin tiers, OI/position caps, price bands | **Notional-tiered 1–50x initial (business decision), 0.5–5% MMR, OI/position caps, mark-relative price bands, fill-time re-check** | Contract spec, pre-trade risk |
| **D10** | Reduce-only enforcement | Risk-layer reservation; engine order flag/matcher enforcement | **Risk-layer reservation v1**; revisit if races are material | Order semantics, engine changes |
| **D11** | Perp-ledger ordering/sharding | One perp cell; user-range cells; per-symbol cells | **DECIDED 2026-12-05: user-range cells aligned with the spot/order-system shards; engine per symbol; cross-cell fills use clearing accounts** | Scaling, cross margin |
| **D12** | Performance target | 10k/100k/1M fills/s; position counts; p99 | **100k fills/s/cell, p99 amortized apply < 10 µs/fill (entry p99 recorded at page size), 1M positions (hypothesis)**; validate and re-scope | State layout, snapshot, deployment |
| **D13** | Release/versioning | Perp ledger independent v1; unified ledger version; CRD | **Independent perp wire/snapshot (currently v6), separate PerpLedgerService, spot ledger unchanged** | Rollout, operator, images |
| **D14** | Fee policy | Maker/taker rates, liquidation fee, funding fee, rebates | **Quote maker/taker tiers, liquidation fee to the grouped insurance pool, no funding fee**; business decision | PnL, insurance pool |
| **D15** | Compliance/reporting | Jurisdiction, KYC, retention, surveillance, tax | **Decide before public launch**; private position data and audit trail | Production approval |
| **D16** | API/UI scope | Minimal trade/position vs full risk desk | **Positions, margin, PnL, liq price, funding, risk first; advanced order types later** | BFF/terminal workstream |
| **D17** | Perp chart of accounts | Per-instrument clearing; global clearing; separate funding pool | **Per-instrument clearing + funding pool + grouped insurance pools (`InsurancePoolId`) + fee accounts; no off-ledger PnL** | Ledger accounting, audit, snapshot |
| **D18** | Bridge/escrow model | Dedicated bridge Raft group; worker + durable transfer table in one ledger; direct spot transfer | **DECIDED 2026-12-06: idempotent `perp-bridge` worker + durable transfer table in the perp ledger; spot escrow is a reserved spot user using existing `Deposit`/`Withdraw`; reconciliation gates new risk**; no per-fill handoff | Collateral safety, release/ops |
| **D19** | Cross-product margin | Separate spot/perp accounts; future portfolio margin; unified ledger | **Separate accounts v1**, but every major venue offers cross/portfolio margin; this is the main competitive gap. Define a portfolio-margin aggregator or the unified-ledger fallback before pro/market-maker launch | Long-term account model, D1 |
| **D20** | Mark transport/WAL budget | Per-tick `SetMarkPrice`; 1 s batched `SetMarkPrices`; off-ledger mark + decision-only command mark + optional checkpoint | **Mark is an off-ledger risk input; live mark 1–3 s; normal placements/fills carry zero mark bytes; risk/trigger decisions (`StartLiquidation`, `TriggerPerpConditional`, `AdlDecision`) carry the mark/sequence they used, plus an optional 60 s `SetMarkCheckpoint` for read/restart; no mark tick stream and no mark-tick ordering**; attestation open | Mark service, WAL sizing, liquidation latency |
| **D21** | Event routing and cross-cell fills | One cell + multi-target ingestor; sequence→cell router + two-posting/clearing; engine user/cell tag | **DECIDED 2026-12-06: one cell v1 with a multi-target coalescing ingestor; when sharded, a dispatcher sequence→cell map routes each stream once and cross-cell fills use two idempotent postings + clearing with a completeness/close-only contract** (implemented in v5: binding log, `ApplyPerpPostings`, target close-only); engine tag rejected for v1 | Sharding, ingest fan-out, fill atomicity |

### MVP decision scope (2026-12-06)

The user-facing MVP verifies the architecture end to end, not the full production risk policy:

- **D4:** one collateral asset (USDT), perp-ledger accounts, spot escrow bridge. Fundamental
  flows only; multi-asset/cross-collateral and chain rails are deferred.
- **D6:** the published mark is the Binance USD-M index price. The mark service keeps the
  three-reference median implementation and live multi-venue adapters for the production path;
  the MVP records the single-source choice and its lab limitation explicitly.
- **D8:** mark-price partial-first liquidation with bankruptcy-price settlement, grouped
  insurance pool absorption, engine-order ADL plus an insurance-vault backstop auction at the
  bankruptcy price, then the margin-clawback and pro-rata socialized-loss fallback. The 100k drill
  and latency SLO are in `docs/perp/LIQUIDATION_AND_FUNDING.md`; cross-margin and dynamic curves remain
  later policy slices.

### The next decisions to schedule

D1, D2, D11, D18 and D21 are settled. The remaining implementation gate:

1. **D4 collateral/bridge** — how users move USDT and how escrow is reconciled.
2. **D6 oracle/mark** — without a trustworthy mark, margin, PnL and liquidation are not safe.
3. **D8 liquidation/shortfall** — the insurance fund, ADL and socialized-loss policy determine
   whether the market can survive its first large liquidation.
4. **D20 mark transport/WAL budget** — mark is an off-ledger risk input, not a ledger tick or an
   order/fill field. Only risk/trigger decisions carry the mark they used; an optional 60 s
   checkpoint covers read/restart. Normal trading writes zero mark bytes.

The foundation, margin core, TP/SL decision log, D21 router, collateral bridge, live mark service
and the funding/liquidation/ADL MVP are implemented. D4/D6/D8 are recorded at the MVP scope above;
the deferred scenarios are tracked in `TODO.md` under #46f/#46g.

---

## 11. Test and acceptance plan

- **Property/model tests:** long/short PnL, average entry, partial close, price-weighted funding,
  tiered margin, liquidation price, price-band math, rounding and overflow against a reference
  model; randomized traces with seeds.
- **Formula conformance:** reproduce the published Binance/OKX/Bybit mark and funding examples
  (median components, `8/N` normalization, cap/clamp) to the documented precision.
- **Determinism/replay:** the same decision/execution/funding/intent stream produces the same state
  hash on every perp voter and after restart. Duplicate `decision_id`s are ignored; stale
  `position_seq`/`order_seq` decisions are rejected; replay never re-evaluates a decision against a
  live mark.
- **Bridge:** spot→perp→spot round trips, duplicate `transfer_id`, worker crash between the two
  ledgers, escrow/liability reconciliation after restart, and a stuck transfer alert.
- **Integration:** BFF→perp ledger intent→perp dispatcher→engine→perp ingestor→position;
  cancel/amend; partial fill; reduce-only; mark-price TP/SL `TriggerPerpConditional`; 202 status;
  close and settle.
- **Failure:** crash between engine fill and perp apply; duplicate/out-of-order pages; decision
  accepted but its outbox/engine order lost; perp leader kill; engine leader change; mark staleness;
  oracle divergence; liquidation order failure; insurance depletion; snapshot install for a late
  perp voter; bridge worker loss.
- **Isolation:** spot ledger upgrade/restart while perp runs; perp release while spot runs; no
  perp command in the spot wire/snapshot.
- **Load:** 100k fills/s, 1M open positions, 1–3 s live marks with a 60 s ledger checkpoint,
  decision-trigger rate, funding boundary, snapshot and restart times, p50/p99 apply and query
  latency; assert normal fills/placements write zero mark bytes and decisions do not dominate log
  growth.
- **Chaos/security:** oracle manipulation, price-band triggers (including resting-order sweeps),
  a correlated crash that depletes one grouped insurance pool without touching the others, ADL
  ranking, liquidation cascade, rate limits, auth, private-data isolation, audit reconstruction.
- **Acceptance:** one linear isolated perp market trades, funds, liquidates and recovers through a
  perp leader kill, while the spot ledger is upgraded independently and the bridge reconciles.

---

## 12. Main risks

| Risk | Mitigation |
|---|---|
| Mark updates overload the WAL | No mark on normal placements/fills; only risk/trigger decisions carry the mark they used; optional 60 s checkpoint; latest mark is a read/backstop checkpoint, not a tick stream. |
| Bridge/escrow mismatch or stuck transfer | Idempotent transfer IDs, durable transfer table, reconciliation alert, block new risk when backing is not exact. |
| Two ledgers to operate | Reuse the ledger/control-plane patterns; independent backups/restores/rollouts; shared runbooks. |
| Perp feature release coupling | Separate perp wire/snapshot/service; spot ledger untouched; stable bridge/engine interfaces. |
| Oracle/mark manipulation or stale mark | Multiple sources, robust aggregation, deviation/staleness halt, circuit breaker, public mark/funding audit. |
| Liquidation cascade / insurance depletion | Grouped/capitalized insurance pools, incremental partial liquidation, ADL/socialized-loss policy, OI and leverage caps, drills. |
| Perp collateral/position divergence | One perp Raft log for both; idempotent event ids; state hash and reconciliation. |
| Perp ledger apply/memory growth | O(1) positions, cumulative funding, COW/incremental snapshots, user-range sharding, retention limits. |
| Cross-symbol/cross-cell ordering | Isolated v1; define the perp ledger log as the total order; use the clearing-account pattern before cross margin. |
| Reduce-only race | Position-size reservations on open orders; re-check on fills; engine flag if needed. |
| Cross-product margin gap | Every major venue offers cross/portfolio margin; keep the perp ledger boundary clean, define the portfolio-margin aggregator or the unified-ledger fallback (D19) before pro/market-maker launch. |
| Regulatory/audit | Jurisdiction, KYC, retention and surveillance decisions before launch; private-data isolation. |
| Scope explosion | Fixed v1 contract (linear/isolated/USDT) and explicit deferred list. |

---

## 13. References

- [`PERPETUAL_SCALE_AUDIT.md`](./PERPETUAL_SCALE_AUDIT.md) — thousands of symbols / ~1M
  positions, capacity and WAL/snapshot math.
- [`PERPETUAL_INDUSTRY_NOTES.md`](./PERPETUAL_INDUSTRY_NOTES.md) — Binance/OKX/Bybit/Hyperliquid/
  dYdX/Deribit mechanics and sources.
- [`FEE_DEDUCTION.md`](../spot/FEE_DEDUCTION.md) §3.2 — derivatives fees/instrument metadata and the
  “risk layer owns margin/PnL/liquidation” boundary.
- [`DEMO_ORDER_SYSTEM.md`](../DEMO_ORDER_SYSTEM.md) — current demo perpetual overlay and its limits.
- [`IN_MEMORY_ASSET_MANAGEMENT.md`](../spot/IN_MEMORY_ASSET_MANAGEMENT.md) — single-writer, journal +
  snapshot, database-as-projection principles.
- [`LEDGER_SCALING.md`](../LEDGER_SCALING.md) — user-range cells and cross-cell clearing accounts.
- [`ORDER_TYPES_V11.md`](../ORDER_TYPES_V11.md) — existing order/STP semantics to reuse.
- [`MATCH_RESULTS.md`](../MATCH_RESULTS.md) — event cursor, idempotency and retention.
- [`VOTER_SIZING.md`](../VOTER_SIZING.md) — three/five-voter deployment constraints.
